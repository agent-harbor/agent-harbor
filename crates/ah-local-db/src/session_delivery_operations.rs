// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable session-input inbox and delivery-operation journal.
//!
//! A row is committed before a prompt is offered to a live subscriber or a
//! resumed process.  The transport boundary is split deliberately:
//!
//! * `claimed` has a DB-time lease and is safe to recover to `pending` because
//!   no bytes have been sent;
//! * `in_flight` means the side effect may have started, so an expired lease is
//!   quarantined as `uncertain`, never blindly retried;
//! * `acknowledged` means the transport accepted the stable operation id;
//!   finalization can be retried without repeating transport;
//! * `delivered` is committed in the same transaction as canonical history and
//!   any suggestion/feedback terminal state.
//!
//! This is the focused, session-scoped analogue of [`crate::operations`].  It
//! cannot promise exactly-once delivery: a crash between a consumer accepting a
//! prompt and recording that acknowledgement is inherently ambiguous unless the
//! downstream consumer can reconcile the stable `operation_id`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Any, AnyPool, Row, Transaction};

use crate::db_time::{conn_is_postgres, db_now_conn, db_now_plus_conn};
#[cfg(test)]
use crate::dialect::portable;
use crate::dialect::portable_conn;

/// Derive the dedicated hosted worker role for the product-owned delivery
/// journal. The pinned platform worker registry is intentionally exact, so a
/// newer product relation cannot be granted directly to that role. Production
/// keeps a readable stable name; isolated fixtures use a bounded digest so even
/// a maximal valid platform role remains within PostgreSQL's 63-byte limit.
pub fn hosted_session_delivery_worker_role(platform_worker_role: &str) -> crate::Result<String> {
    if platform_worker_role.is_empty()
        || !platform_worker_role
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(crate::Error::generic(
            "platform worker role must be a non-empty ASCII SQL identifier",
        ));
    }
    if platform_worker_role == "ah_worker" {
        return Ok("ah_session_delivery_worker".to_string());
    }
    let digest = format!("{:x}", Sha256::digest(platform_worker_role.as_bytes()));
    Ok(format!("ah_session_delivery_worker_{}", &digest[..16]))
}

/// Durable state of a session input delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionDeliveryState {
    Pending,
    Claimed,
    InFlight,
    Acknowledged,
    Uncertain,
    Delivered,
    Rejected,
    Reconciled,
}

impl SessionDeliveryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::InFlight => "in_flight",
            Self::Acknowledged => "acknowledged",
            Self::Uncertain => "uncertain",
            Self::Delivered => "delivered",
            Self::Rejected => "rejected",
            Self::Reconciled => "reconciled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "claimed" => Self::Claimed,
            "in_flight" => Self::InFlight,
            "acknowledged" => Self::Acknowledged,
            "uncertain" => Self::Uncertain,
            "delivered" => Self::Delivered,
            "rejected" => Self::Rejected,
            "reconciled" => Self::Reconciled,
            _ => return None,
        })
    }
}

/// One canonical history event projected when a delivery is finalized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeliveryEvent {
    pub kind: String,
    pub payload: String,
}

/// Audit record committed with a suggestion approval.
///
/// Approval may be finalized by the background delivery worker after the HTTP
/// request which created the operation has gone away.  Keeping the complete
/// record in the immutable operation payload lets that worker commit audit,
/// source state, history, and the terminal delivery state in one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeliveryAuditEvent {
    pub action: String,
    pub details: serde_json::Value,
}

impl SessionDeliveryAuditEvent {
    fn validate(&self, decided_by: &str) -> SessionDeliveryStoreResult<()> {
        if !matches!(
            self.action.as_str(),
            "suggest:approve" | "suggest:auto_approve"
        ) {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "unsupported durable suggestion audit action {:?}",
                self.action
            )));
        }
        let Some(details) = self.details.as_object() else {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion audit details must be a JSON object".to_string(),
            ));
        };
        if decided_by.trim().is_empty() || decided_by.len() > 256 {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion audit decision actor must contain 1-256 UTF-8 bytes"
                    .to_string(),
            ));
        }
        if details.get("actor").and_then(serde_json::Value::as_str) != Some(decided_by)
            || details.get("approver").and_then(serde_json::Value::as_str) != Some(decided_by)
        {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion audit actor must match the decision actor".to_string(),
            ));
        }
        let originator =
            details.get("originator").and_then(serde_json::Value::as_str).ok_or_else(|| {
                SessionDeliveryStoreError::Invalid(
                    "durable suggestion audit requires an originator".to_string(),
                )
            })?;
        if originator.trim().is_empty() || originator.len() > 256 {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion audit originator must contain 1-256 UTF-8 bytes".to_string(),
            ));
        }
        if serde_json::to_string(&self.details)?.len() > 16_384 {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion audit details exceed 16384 bytes".to_string(),
            ));
        }
        Ok(())
    }
}

/// Source object completed atomically with delivered history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionDeliveryCompletion {
    Direct,
    Suggestion {
        suggestion_id: String,
        decided_by: String,
        edited_body: Option<String>,
        decided_at: i64,
        /// Audit events which are part of the durable approval decision.
        #[serde(default)]
        audit_events: Vec<SessionDeliveryAuditEvent>,
    },
    Feedback {
        feedback_id: i64,
        response_json: String,
        /// Optional human comment finalized with the response. The default
        /// preserves decoding of operation rows created before this field was
        /// added to the tagged JSON payload.
        #[serde(default)]
        response_comment: Option<String>,
        /// Authenticated human responder, when the calling surface has one.
        /// Manager answers intentionally leave this unset.
        #[serde(default)]
        responder_user_id: Option<String>,
    },
}

impl SessionDeliveryCompletion {
    fn validate(&self) -> SessionDeliveryStoreResult<()> {
        let Self::Suggestion {
            decided_by,
            audit_events,
            ..
        } = self
        else {
            return Ok(());
        };

        // Every approval, including automatic approval, has one common
        // approval record. Automatic policy decisions add exactly one second
        // record in canonical order. Empty, duplicated, or reordered vectors
        // would let a malformed durable operation reach Approved without the
        // audit contract the public workflow promises.
        if audit_events.is_empty() || audit_events.len() > 2 {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion approval requires one or two audit events".to_string(),
            ));
        }
        if audit_events[0].action != "suggest:approve"
            || audit_events.get(1).is_some_and(|audit| audit.action != "suggest:auto_approve")
        {
            return Err(SessionDeliveryStoreError::Invalid(
                "durable suggestion audit events are not in canonical approval order".to_string(),
            ));
        }
        for audit in audit_events {
            audit.validate(decided_by)?;
        }
        Ok(())
    }

    fn source(&self) -> (&'static str, Option<String>) {
        match self {
            Self::Direct => ("direct", None),
            Self::Suggestion { suggestion_id, .. } => ("suggestion", Some(suggestion_id.clone())),
            Self::Feedback { feedback_id, .. } => ("feedback", Some(feedback_id.to_string())),
        }
    }

    /// Whether a caller is retrying the same logical source decision. Wall
    /// clock fields are fixed by the first durable reservation; a retry may be
    /// constructed later, but it may not change the approver, edit, or answer.
    pub fn retry_compatible(&self, candidate: &Self) -> bool {
        match (self, candidate) {
            (Self::Direct, Self::Direct) => true,
            (
                Self::Suggestion {
                    suggestion_id,
                    decided_by,
                    edited_body,
                    audit_events,
                    ..
                },
                Self::Suggestion {
                    suggestion_id: candidate_id,
                    decided_by: candidate_decider,
                    edited_body: candidate_edit,
                    audit_events: candidate_audit_events,
                    ..
                },
            ) => {
                suggestion_id == candidate_id
                    && decided_by == candidate_decider
                    && edited_body == candidate_edit
                    && audit_events == candidate_audit_events
            }
            (
                Self::Feedback {
                    feedback_id,
                    response_json,
                    response_comment,
                    responder_user_id,
                },
                Self::Feedback {
                    feedback_id: candidate_id,
                    response_json: candidate_response,
                    response_comment: candidate_comment,
                    responder_user_id: candidate_responder,
                },
            ) => {
                feedback_id == candidate_id
                    && response_json == candidate_response
                    && response_comment == candidate_comment
                    && responder_user_id == candidate_responder
            }
            _ => false,
        }
    }
}

/// Input used to create a durable inbox entry.
#[derive(Debug, Clone)]
pub struct NewSessionDelivery {
    pub operation_id: String,
    pub session_id: String,
    pub org_id: String,
    pub message: String,
    /// Canonical identity of the complete caller payload. This is separate
    /// from `message` because attribution and other delivery metadata can
    /// change while rendering the same prompt text.
    pub idempotency_key: String,
    pub events: Vec<SessionDeliveryEvent>,
    pub completion: SessionDeliveryCompletion,
}

/// Persisted delivery operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDeliveryOperation {
    pub operation_id: String,
    pub session_id: String,
    pub org_id: String,
    pub delivery_sequence: i64,
    pub source_kind: String,
    pub source_id: Option<String>,
    pub message: String,
    pub idempotency_key: String,
    /// Session status observed under the same session-row lock as enqueue.
    pub enqueued_status: Option<String>,
    pub events: Vec<SessionDeliveryEvent>,
    pub completion: SessionDeliveryCompletion,
    pub state: SessionDeliveryState,
    pub claim_owner: Option<String>,
    pub claim_deadline: Option<String>,
    pub attempt: i64,
    pub transport_acked_at: Option<String>,
    pub last_error: Option<String>,
    pub reconciliation_outcome: Option<String>,
    /// Set after every committed history row reaches the configured AHR/index
    /// mirror and in-process projection.
    pub projection_completed_at: Option<String>,
    /// What confirmed the delivery ([`DELIVERY_EVIDENCE_STRUCTURED`],
    /// [`DELIVERY_EVIDENCE_BOUNDARY`], [`DELIVERY_EVIDENCE_BOUNDARY_UNCONFIRMED`],
    /// [`DELIVERY_EVIDENCE_CHANNEL`], [`DELIVERY_EVIDENCE_TERMINAL_UNVERIFIED`]);
    /// `None` while nothing has.
    pub delivery_evidence: Option<String>,
    /// When the session's recorder saw the agent start the turn the message
    /// submitted.
    pub processed_at: Option<String>,
}

/// [`SessionDeliveryOperation::delivery_evidence`]: a structured-prompt
/// consumer accepted the message as a turn.
pub const DELIVERY_EVIDENCE_STRUCTURED: &str = "structured";
/// [`SessionDeliveryOperation::delivery_evidence`]: the session's recorder
/// submitted the message at the agent's prompt boundary and confirmed the
/// submit (`specs/Session-Lifecycle.md` § Unified Delivery).
pub const DELIVERY_EVIDENCE_BOUNDARY: &str = "boundary";
/// [`SessionDeliveryOperation::delivery_evidence`]: written to the terminal of
/// a recorder that predates boundary delivery; nothing confirms it reached
/// the agent.
pub const DELIVERY_EVIDENCE_TERMINAL_UNVERIFIED: &str = "terminal_unverified";
/// [`SessionDeliveryOperation::delivery_evidence`]: the session's recorder
/// typed the message at the agent's prompt boundary and wrote its submit key,
/// and could not read the agent's composer to confirm the submit. Accepted,
/// never delivered, and never processed.
pub const DELIVERY_EVIDENCE_BOUNDARY_UNCONFIRMED: &str = "boundary_unconfirmed";
/// [`SessionDeliveryOperation::delivery_evidence`]: delivered on the
/// session's notification channel as a `session.messaged` pointer, with no
/// keystrokes (`specs/Agent-Notification-Channel.md` ANC-AREQ7). The row says
/// only that the pointer was published: whether the agent's reader wrote it
/// out is in the notification store, and the hub reads it there
/// (`promptStatus`); the agent's retrieval of the text is
/// [`SessionDeliveryOperation::processed_at`].
pub const DELIVERY_EVIDENCE_CHANNEL: &str = "channel";

/// How far a message got into the agent (`specs/REST-Service/API.md`,
/// `promptStatus`, a proposed amendment).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptStatus {
    /// Committed, with no evidence yet that the agent received it.
    Accepted,
    /// The agent received it as a turn of its own.
    Delivered,
    /// The agent started the turn it submitted.
    Processed,
}

impl PromptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Delivered => "delivered",
            Self::Processed => "processed",
        }
    }
}

impl SessionDeliveryOperation {
    /// How far the message got into the agent, by what confirmed it: a raw
    /// terminal write, or a boundary submit the recorder could not confirm,
    /// confirms nothing, so it stays accepted.
    pub fn prompt_status(&self) -> PromptStatus {
        if self.processed_at.is_some() {
            return PromptStatus::Processed;
        }
        let transport_confirmed = matches!(
            self.state,
            SessionDeliveryState::Acknowledged | SessionDeliveryState::Delivered
        ) || (self.state == SessionDeliveryState::Reconciled
            && self.reconciliation_outcome.as_deref() == Some("delivered"));
        let evidence_confirms = match self.delivery_evidence.as_deref() {
            // A channel pointer is delivered when the agent's reader wrote
            // it out, which only the notification store knows.
            Some(
                DELIVERY_EVIDENCE_TERMINAL_UNVERIFIED
                | DELIVERY_EVIDENCE_BOUNDARY_UNCONFIRMED
                | DELIVERY_EVIDENCE_CHANNEL,
            ) => false,
            // A row from before the evidence column, or a route that records
            // none, keeps what its state says.
            _ => true,
        };
        if transport_confirmed && evidence_confirms {
            PromptStatus::Delivered
        } else {
            PromptStatus::Accepted
        }
    }
}

/// Result of trying to claim one stable operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionDeliveryClaim {
    Send(SessionDeliveryOperation),
    Finalize(SessionDeliveryOperation),
    AlreadyDelivered(SessionDeliveryOperation),
    Uncertain(SessionDeliveryOperation),
    Busy(SessionDeliveryOperation),
    BlockedByEarlierOperation(SessionDeliveryOperation),
}

/// Finalization result.  `newly_finalized` is false for an idempotent replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDeliveryFinalization {
    pub operation: SessionDeliveryOperation,
    pub newly_finalized: bool,
}

/// One committed delivery event paired with its authoritative session cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDeliveryProjectionEvent {
    pub sequence: i64,
    pub event: SessionDeliveryEvent,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionDeliveryStoreError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("persistence error: {0}")]
    Persistence(#[from] crate::Error),
    #[error("session delivery operation {0} does not exist")]
    NotFound(String),
    #[error("session delivery operation {operation_id} lost its claim owned by {owner}")]
    ClaimLost { operation_id: String, owner: String },
    #[error("invalid session delivery operation: {0}")]
    Invalid(String),
}

pub type SessionDeliveryStoreResult<T> = std::result::Result<T, SessionDeliveryStoreError>;

/// Derive the stable transport identity for a suggestion or feedback source.
///
/// Every variable component is length-prefixed before hashing, so identities
/// cannot alias through separators. Including organization and session keeps
/// source-local integer identifiers safe across tenants and restored stores.
pub fn stable_session_delivery_operation_id(
    org_id: &str,
    session_id: &str,
    source_kind: &str,
    source_id: &str,
) -> String {
    let mut digest = Sha256::new();
    for component in [org_id, session_id, source_kind, source_id] {
        digest.update(component.len().to_be_bytes());
        digest.update(component.as_bytes());
    }
    format!("session-{source_kind}-{:x}", digest.finalize())
}

/// Store over the shared application database.
pub struct SessionDeliveryStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    org_id: Option<String>,
    /// Run inside the transaction of every `session_events` insert the
    /// journal makes ([`crate::SessionEventHook`]).
    hook: Option<crate::SharedSessionEventHook>,
}

const SELECT_COLUMNS: &str = "operation_id, session_id, org_id, delivery_sequence, \
    source_kind, source_id, message, idempotency_key, enqueued_status, events_json, completion_json, state, \
    claim_owner, claim_deadline, attempt, transport_acked_at, last_error, \
    reconciliation_outcome, projection_completed_at, delivery_evidence, processed_at";

impl<'a> SessionDeliveryStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
            org_id: None,
            hook: None,
        }
    }

    /// This store, running `hook` inside the transaction of every session
    /// event it appends, as [`crate::SessionEventStore::with_hook`] does.
    #[must_use]
    pub fn with_hook(mut self, hook: Option<crate::SharedSessionEventHook>) -> Self {
        self.hook = hook;
        self
    }

    /// Construct a request-scoped journal store. PostgreSQL operations use one
    /// signed, transaction-local organization context; SQLite uses the same
    /// transaction shape without an RLS context provider.
    pub fn for_database(database: &'a crate::Database, org_id: &str) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            org_id: Some(org_id.to_string()),
            hook: None,
        }
    }

    async fn begin_operation(&self) -> SessionDeliveryStoreResult<Transaction<'_, Any>> {
        match (self.database, self.org_id.as_deref()) {
            (Some(database), Some(org_id)) => Ok(database.begin_tenant_tx(org_id).await?),
            (None, None) => Ok(self.pool.begin().await?),
            _ => Err(SessionDeliveryStoreError::Invalid(
                "incomplete tenant-scoped delivery store configuration".to_string(),
            )),
        }
    }

    /// Acquire the database write lock for one journal row before calculating
    /// a lease deadline. A no-op update is portable across SQLite and
    /// PostgreSQL and prevents lock-wait time from consuming the new lease.
    async fn lock_operation(
        tx: &mut Transaction<'_, Any>,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<bool> {
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations SET operation_id = operation_id \
             WHERE operation_id = ?",
        );
        Ok(sqlx::query(&sql).bind(operation_id).execute(tx.as_mut()).await?.rows_affected() == 1)
    }

    fn decode(row: &sqlx::any::AnyRow) -> SessionDeliveryStoreResult<SessionDeliveryOperation> {
        let state_tag: String = row.try_get("state")?;
        let state = SessionDeliveryState::parse(&state_tag).ok_or_else(|| {
            SessionDeliveryStoreError::Invalid(format!("unknown state {state_tag:?}"))
        })?;
        let events_json: String = row.try_get("events_json")?;
        let completion_json: String = row.try_get("completion_json")?;
        Ok(SessionDeliveryOperation {
            operation_id: row.try_get("operation_id")?,
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
            delivery_sequence: row.try_get("delivery_sequence")?,
            source_kind: row.try_get("source_kind")?,
            source_id: row.try_get("source_id")?,
            message: row.try_get("message")?,
            idempotency_key: row.try_get("idempotency_key")?,
            enqueued_status: row.try_get("enqueued_status")?,
            events: serde_json::from_str(&events_json)?,
            completion: serde_json::from_str(&completion_json)?,
            state,
            claim_owner: row.try_get("claim_owner")?,
            claim_deadline: row.try_get("claim_deadline")?,
            attempt: row.try_get("attempt")?,
            transport_acked_at: row.try_get("transport_acked_at")?,
            last_error: row.try_get("last_error")?,
            reconciliation_outcome: row.try_get("reconciliation_outcome")?,
            projection_completed_at: row.try_get("projection_completed_at")?,
            delivery_evidence: row.try_get("delivery_evidence")?,
            processed_at: row.try_get("processed_at")?,
        })
    }

    pub async fn get(
        &self,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<Option<SessionDeliveryOperation>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE operation_id = ?"
            ),
        );
        let row = sqlx::query(&sql).bind(operation_id).fetch_optional(tx.as_mut()).await?;
        let operation = row.as_ref().map(Self::decode).transpose()?;
        tx.commit().await?;
        Ok(operation)
    }

    /// Load an operation only when it belongs to the addressed session and
    /// organization. Request-facing callers must use this form even when
    /// PostgreSQL RLS is also active; SQLite and maintenance connections do not
    /// provide that implicit boundary.
    pub async fn get_for_session(
        &self,
        operation_id: &str,
        session_id: &str,
        org_id: &str,
    ) -> SessionDeliveryStoreResult<Option<SessionDeliveryOperation>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE operation_id = ? AND session_id = ? AND org_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(operation_id)
            .bind(session_id)
            .bind(org_id)
            .fetch_optional(tx.as_mut())
            .await?;
        let operation = row.as_ref().map(Self::decode).transpose()?;
        tx.commit().await?;
        Ok(operation)
    }

    pub async fn get_for_source(
        &self,
        org_id: &str,
        source_kind: &str,
        source_id: &str,
    ) -> SessionDeliveryStoreResult<Option<SessionDeliveryOperation>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE org_id = ? AND source_kind = ? AND source_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(source_kind)
            .bind(source_id)
            .fetch_optional(tx.as_mut())
            .await?;
        let operation = row.as_ref().map(Self::decode).transpose()?;
        tx.commit().await?;
        Ok(operation)
    }

    /// Commit an input before transport. Repeating the same stable operation id
    /// is idempotent only when every immutable field matches.
    pub async fn enqueue(
        &self,
        input: &NewSessionDelivery,
    ) -> SessionDeliveryStoreResult<SessionDeliveryOperation> {
        self.enqueue_internal(input, None).await
    }

    /// Commit an input and, when the session is already running, reserve its
    /// pre-send lease for the request that performed the append. The append
    /// and lease are one transaction, so a concurrent subscriber-registration
    /// recovery drain cannot steal an input between those two steps.
    pub async fn enqueue_claimed(
        &self,
        input: &NewSessionDelivery,
        owner: &str,
        ttl_secs: i64,
    ) -> SessionDeliveryStoreResult<SessionDeliveryOperation> {
        self.enqueue_internal(input, Some((owner, ttl_secs))).await
    }

    async fn enqueue_internal(
        &self,
        input: &NewSessionDelivery,
        preclaim: Option<(&str, i64)>,
    ) -> SessionDeliveryStoreResult<SessionDeliveryOperation> {
        input.completion.validate()?;
        let events_json = serde_json::to_string(&input.events)?;
        let completion_json = serde_json::to_string(&input.completion)?;
        let (source_kind, source_id) = input.completion.source();

        for _ in 0..16 {
            let mut tx = self.begin_operation().await?;
            let now = db_now_conn(tx.as_mut()).await?;
            // Take the same per-session write lock used by the activation
            // barrier. The status read and inbox append therefore share one
            // routing cut on both SQLite and PostgreSQL.
            let org_expression = if conn_is_postgres(tx.as_mut()) {
                "CAST(? AS UUID)"
            } else {
                "?"
            };
            let lock_session_sql = portable_conn(
                &mut tx,
                &format!(
                    "UPDATE sessions SET status = status WHERE id = ? AND org_id = {org_expression}"
                ),
            );
            let locked = sqlx::query(&lock_session_sql)
                .bind(&input.session_id)
                .bind(&input.org_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            if locked != 1 {
                let _ = tx.rollback().await;
                return Err(SessionDeliveryStoreError::Invalid(format!(
                    "session {} does not exist in organization {}",
                    input.session_id, input.org_id
                )));
            }
            let status_sql = portable_conn(&mut tx, "SELECT status FROM sessions WHERE id = ?");
            let enqueued_status: Option<String> = sqlx::query(&status_sql)
                .bind(&input.session_id)
                .fetch_optional(&mut *tx)
                .await?
                .map(|row| row.try_get("status"))
                .transpose()?;
            let next_sql = portable_conn(
                &mut tx,
                "SELECT COALESCE(MAX(delivery_sequence), 0) + 1 AS next \
                 FROM session_delivery_operations WHERE session_id = ?",
            );
            let next: i64 = sqlx::query(&next_sql)
                .bind(&input.session_id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("next")?;
            let insert_sql = portable_conn(
                &mut tx,
                "INSERT INTO session_delivery_operations \
                 (operation_id, session_id, org_id, delivery_sequence, source_kind, \
                  source_id, message, idempotency_key, enqueued_status, events_json, completion_json, state, attempt, \
                  created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', 0, ?, ?) \
                 ON CONFLICT(operation_id) DO NOTHING",
            );
            let inserted = match sqlx::query(&insert_sql)
                .bind(&input.operation_id)
                .bind(&input.session_id)
                .bind(&input.org_id)
                .bind(next)
                .bind(source_kind)
                .bind(&source_id)
                .bind(&input.message)
                .bind(&input.idempotency_key)
                .bind(&enqueued_status)
                .bind(&events_json)
                .bind(&completion_json)
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await
            {
                Ok(result) => result.rows_affected() == 1,
                Err(error) => {
                    let _ = tx.rollback().await;
                    if self.get(&input.operation_id).await?.is_some() {
                        break;
                    }
                    // A concurrent per-session sequence allocation is the only
                    // expected retryable error. A bounded retry ultimately
                    // surfaces the real database error below.
                    if error.to_string().contains("delivery_sequence")
                        || error.to_string().contains("UNIQUE constraint failed")
                        || error.to_string().contains("duplicate key")
                    {
                        continue;
                    }
                    return Err(error.into());
                }
            };

            let mut reserve_resume = inserted;
            if !inserted {
                let existing_sql = portable_conn(
                    &mut tx,
                    &format!(
                        "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                         WHERE operation_id = ?"
                    ),
                );
                let existing_row = sqlx::query(&existing_sql)
                    .bind(&input.operation_id)
                    .fetch_one(&mut *tx)
                    .await?;
                let existing = Self::decode(&existing_row)?;
                if existing.session_id != input.session_id
                    || existing.org_id != input.org_id
                    || existing.message != input.message
                    || existing.idempotency_key != input.idempotency_key
                    || existing.events != input.events
                    || !existing.completion.retry_compatible(&input.completion)
                {
                    let _ = tx.rollback().await;
                    return Err(SessionDeliveryStoreError::Invalid(format!(
                        "stable operation id {} was reused with different input",
                        input.operation_id
                    )));
                }

                // A known-not-delivered operation may be retried against the
                // session's current routing cut. Preserve the original events
                // and completion timestamp, but refresh the status observed
                // atomically with this retry and reserve Dormant -> Resuming
                // again if necessary. Ambiguous and post-ack states are never
                // rearmed by an ordinary request retry.
                reserve_resume = matches!(
                    existing.state,
                    SessionDeliveryState::Pending | SessionDeliveryState::Rejected
                ) || (existing.state == SessionDeliveryState::Reconciled
                    && existing.reconciliation_outcome.as_deref() == Some("not_delivered"));
                if reserve_resume {
                    let refresh_sql = portable_conn(
                        &mut tx,
                        "UPDATE session_delivery_operations SET enqueued_status = ?, updated_at = ? \
                         WHERE operation_id = ?",
                    );
                    sqlx::query(&refresh_sql)
                        .bind(&enqueued_status)
                        .bind(&now)
                        .bind(&input.operation_id)
                        .execute(&mut *tx)
                        .await?;
                }
            }

            if inserted {
                let reserve_result = match &input.completion {
                    SessionDeliveryCompletion::Direct => None,
                    SessionDeliveryCompletion::Suggestion { suggestion_id, .. } => {
                        let sql = portable_conn(
                            &mut tx,
                            "UPDATE session_suggestions SET delivery_operation_id = ? \
                             WHERE id = ? AND org_id = ? AND status = 'pending' \
                               AND (delivery_operation_id IS NULL OR delivery_operation_id = ?)",
                        );
                        Some(
                            sqlx::query(&sql)
                                .bind(&input.operation_id)
                                .bind(suggestion_id)
                                .bind(&input.org_id)
                                .bind(&input.operation_id)
                                .execute(&mut *tx)
                                .await?
                                .rows_affected(),
                        )
                    }
                    SessionDeliveryCompletion::Feedback { feedback_id, .. } => {
                        let org_expression = if conn_is_postgres(tx.as_mut()) {
                            "CAST(? AS UUID)"
                        } else {
                            "?"
                        };
                        let sql = portable_conn(
                            &mut tx,
                            &format!(
                                "UPDATE feedback_requests SET delivery_operation_id = ? \
                                 WHERE id = ? AND org_id = {org_expression} \
                                   AND status = 'pending' \
                                   AND (delivery_operation_id IS NULL \
                                        OR delivery_operation_id = ?)"
                            ),
                        );
                        Some(
                            sqlx::query(&sql)
                                .bind(&input.operation_id)
                                .bind(feedback_id)
                                .bind(&input.org_id)
                                .bind(&input.operation_id)
                                .execute(&mut *tx)
                                .await?
                                .rows_affected(),
                        )
                    }
                };
                if reserve_result == Some(0) {
                    let _ = tx.rollback().await;
                    return Err(SessionDeliveryStoreError::Invalid(format!(
                        "{} source {} is not pending or is reserved by another operation",
                        source_kind,
                        source_id.as_deref().unwrap_or("<none>")
                    )));
                }
            }

            // A live caller owns the operation from the instant its durable
            // append commits. Multiple concurrent callers may hold pre-send
            // claims, but the ordered in-flight transition below admits only
            // the oldest unresolved operation. Materialization drains treat
            // any active claim as a fence and therefore cannot race a live
            // request that was visible in their registration watermark.
            if reserve_resume && enqueued_status.as_deref() == Some("running") {
                if let Some((owner, ttl_secs)) = preclaim {
                    // Compute the lease only after acquiring the session lock.
                    // A deadline calculated before a contended enqueue can be
                    // expired at the instant the claimed row becomes visible.
                    let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
                    let preclaim_sql = portable_conn(
                        &mut tx,
                        "UPDATE session_delivery_operations \
                         SET state = 'claimed', claim_owner = ?, claim_deadline = ?, \
                             attempt = attempt + 1, last_error = NULL, \
                             reconciliation_outcome = NULL, updated_at = ? \
                         WHERE operation_id = ? \
                           AND (state IN ('pending', 'rejected') \
                                OR (state = 'reconciled' \
                                    AND reconciliation_outcome = 'not_delivered'))",
                    );
                    sqlx::query(&preclaim_sql)
                        .bind(owner)
                        .bind(&deadline)
                        .bind(&now)
                        .bind(&input.operation_id)
                        .execute(&mut *tx)
                        .await?;
                }
            }

            // An explicit exact retry also has to re-arm a known-not-delivered
            // operation when no live request claim is appropriate. Otherwise a
            // rejected operation retried while the session is provisioning,
            // resuming, or dormant would remain terminal `rejected`; the caller
            // would receive `Queued`, but the materializer would never select
            // the row. Registration recovery excludes rejected rows precisely
            // so only this explicit retry may make it pending again.
            if reserve_resume
                && !(enqueued_status.as_deref() == Some("running") && preclaim.is_some())
            {
                let rearm_sql = portable_conn(
                    &mut tx,
                    "UPDATE session_delivery_operations \
                     SET state = 'pending', claim_owner = NULL, claim_deadline = NULL, \
                         last_error = NULL, reconciliation_outcome = NULL, updated_at = ? \
                     WHERE operation_id = ? \
                       AND (state = 'rejected' OR \
                            (state = 'reconciled' \
                             AND reconciliation_outcome = 'not_delivered'))",
                );
                sqlx::query(&rearm_sql)
                    .bind(&now)
                    .bind(&input.operation_id)
                    .execute(&mut *tx)
                    .await?;
            }

            // The inbox append (or safe retry rearm) and Dormant -> Resuming
            // reservation are one commit. A concurrent producer therefore
            // observes Resuming and queues behind this operation instead of
            // launching a second materializer. Provisioning already has a
            // materializer and Running remains on the live route.
            if reserve_resume
                // `finished` and `reclaimed` join the list for the same
                // reason `completed` is on it: a follow-up prompt to a session
                // whose work ended must reserve a resume rather than be
                // delivered to an agent that is gone. Spelled out rather than
                // derived from a terminal predicate because the list also
                // holds `queued`, `pausing` and `paused`, which are not
                // terminal — what it really enumerates is "Dormant", and
                // `Provisioning`/`Running`/`Resuming` are its complement.
                && enqueued_status.as_deref().is_some_and(|status| {
                    matches!(
                        status,
                        "queued"
                            | "pausing"
                            | "paused"
                            | "stopping"
                            | "stopped"
                            | "interrupted"
                            | "completed"
                            | "failed"
                            | "cancelled"
                            | "finished"
                            | "reclaimed"
                    )
                })
            {
                let reserve_resume_sql = portable_conn(
                    &mut tx,
                    "UPDATE sessions SET status = 'resuming' WHERE id = ? AND status = ?",
                );
                let reserved = sqlx::query(&reserve_resume_sql)
                    .bind(&input.session_id)
                    .bind(enqueued_status.as_deref())
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if reserved != 1 {
                    let _ = tx.rollback().await;
                    continue;
                }
            }
            tx.commit().await?;
            break;
        }

        let record = self
            .get(&input.operation_id)
            .await?
            .ok_or_else(|| SessionDeliveryStoreError::NotFound(input.operation_id.clone()))?;
        if record.session_id != input.session_id
            || record.org_id != input.org_id
            || record.message != input.message
            || record.idempotency_key != input.idempotency_key
            || record.events != input.events
            || !record.completion.retry_compatible(&input.completion)
        {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "stable operation id {} was reused with different input",
                input.operation_id
            )));
        }
        Ok(record)
    }

    /// Recover expired pre-send worker claims and quarantine expired post-send
    /// claims. A live REST request owns its claim through the HTTP response;
    /// if that future disappears before transport, automatic recovery must
    /// reject the operation instead of delivering it behind the caller's back.
    /// Returns `(requeued_before_send, quarantined_after_send)`.
    pub async fn recover_stale_claims(&self) -> SessionDeliveryStoreResult<(u64, u64)> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let abandoned_request_sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET state = 'rejected', claim_owner = NULL, claim_deadline = NULL, \
                 last_error = 'live request ended before transport', updated_at = ? \
             WHERE state = 'claimed' AND claim_deadline IS NOT NULL AND claim_deadline < ? \
               AND claim_owner LIKE 'rest-delivery-%'",
        );
        sqlx::query(&abandoned_request_sql)
            .bind(&now)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        let claimed_sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET state = 'pending', claim_owner = NULL, claim_deadline = NULL, \
                 last_error = 'pre-send claim lease expired', updated_at = ? \
             WHERE state = 'claimed' AND claim_deadline IS NOT NULL AND claim_deadline < ?",
        );
        let claimed = sqlx::query(&claimed_sql)
            .bind(&now)
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        let in_flight_sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET state = 'uncertain', claim_owner = NULL, claim_deadline = NULL, \
                 last_error = 'in-flight claim lease expired; delivery outcome unknown', \
                 updated_at = ? \
             WHERE state = 'in_flight' AND claim_deadline IS NOT NULL AND claim_deadline < ?",
        );
        let in_flight = sqlx::query(&in_flight_sql)
            .bind(&now)
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok((claimed, in_flight))
    }

    /// Claim a stable operation in session order.  Explicit transport
    /// rejections and reconciled-not-delivered operations are retryable using
    /// the same id; uncertain operations are not.
    pub async fn claim(
        &self,
        operation_id: &str,
        owner: &str,
        ttl_secs: i64,
    ) -> SessionDeliveryStoreResult<SessionDeliveryClaim> {
        self.recover_stale_claims().await?;
        let mut tx = self.begin_operation().await?;
        Self::lock_operation(&mut tx, operation_id).await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations AS target \
             SET state = 'claimed', claim_owner = ?, claim_deadline = ?, \
                 attempt = attempt + 1, last_error = NULL, updated_at = ? \
             WHERE operation_id = ? \
               AND (state IN ('pending', 'rejected') \
                    OR (state = 'reconciled' AND reconciliation_outcome = 'not_delivered')) \
               AND NOT EXISTS ( \
                   SELECT 1 FROM session_delivery_operations earlier \
                    WHERE earlier.session_id = target.session_id \
                      AND earlier.delivery_sequence < target.delivery_sequence \
                      AND (earlier.state IN \
                          ('pending', 'claimed', 'in_flight', 'acknowledged', 'uncertain') \
                           OR (earlier.state = 'reconciled' \
                               AND earlier.reconciliation_outcome = 'delivered')) \
               ) \
               AND NOT EXISTS ( \
                   SELECT 1 FROM session_delivery_operations active \
                    WHERE active.session_id = target.session_id \
                      AND active.operation_id <> target.operation_id \
                      AND (active.state IN \
                          ('claimed', 'in_flight', 'acknowledged', 'uncertain') \
                           OR (active.state = 'reconciled' \
                               AND active.reconciliation_outcome = 'delivered')) \
               )",
        );
        let affected = sqlx::query(&sql)
            .bind(owner)
            .bind(&deadline)
            .bind(&now)
            .bind(operation_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        let select_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE operation_id = ?"
            ),
        );
        let row = sqlx::query(&select_sql)
            .bind(operation_id)
            .fetch_optional(tx.as_mut())
            .await?
            .ok_or_else(|| SessionDeliveryStoreError::NotFound(operation_id.to_string()))?;
        let operation = Self::decode(&row)?;
        tx.commit().await?;
        if affected == 1 {
            return Ok(SessionDeliveryClaim::Send(operation));
        }
        Ok(match operation.state {
            SessionDeliveryState::Acknowledged => SessionDeliveryClaim::Finalize(operation),
            SessionDeliveryState::Reconciled
                if operation.reconciliation_outcome.as_deref() == Some("delivered") =>
            {
                SessionDeliveryClaim::Finalize(operation)
            }
            SessionDeliveryState::Delivered => SessionDeliveryClaim::AlreadyDelivered(operation),
            SessionDeliveryState::Uncertain => SessionDeliveryClaim::Uncertain(operation),
            SessionDeliveryState::Claimed | SessionDeliveryState::InFlight => {
                SessionDeliveryClaim::Busy(operation)
            }
            SessionDeliveryState::Pending
            | SessionDeliveryState::Rejected
            | SessionDeliveryState::Reconciled => {
                SessionDeliveryClaim::BlockedByEarlierOperation(operation)
            }
        })
    }

    /// Claim every currently pending input for one materialization batch under
    /// the session-row lock. Inputs appended after this transaction commit stay
    /// pending for the running materializer's next drain iteration.
    ///
    /// Explicitly rejected operations are deliberately excluded. Rejection is
    /// proof that the consumer did not accept the operation, so a caller may
    /// retry that stable operation id explicitly, but a process restart or a
    /// later subscriber registration must not silently turn an already-returned
    /// rejection into a new agent turn.
    pub async fn claim_pending_batch(
        &self,
        session_id: &str,
        owner: &str,
        ttl_secs: i64,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryOperation>> {
        self.claim_pending_batch_through(session_id, owner, ttl_secs, i64::MAX).await
    }

    /// Claim only the ordered pending head visible through `max_delivery_sequence`.
    ///
    /// Structured consumers dispatch one operation at a time. Leasing an
    /// unbounded batch before the first socket exchange lets later leases
    /// expire while earlier operations are still being acknowledged or
    /// projected. This single-head claim keeps every lease fresh at the point
    /// it becomes actionable. A newer live request may already hold its own
    /// pre-send claim; that does not block an older pending head, because the
    /// ordered in-flight transition still prevents the newer request from
    /// crossing transport first.
    pub async fn claim_next_pending_through(
        &self,
        session_id: &str,
        owner: &str,
        ttl_secs: i64,
        max_delivery_sequence: i64,
    ) -> SessionDeliveryStoreResult<Option<SessionDeliveryOperation>> {
        self.recover_stale_claims().await?;
        let mut tx = self.begin_operation().await?;
        let lock_sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET status = status WHERE id = ?",
        );
        let locked = sqlx::query(&lock_sql)
            .bind(session_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if locked != 1 {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "session {session_id} disappeared while claiming durable input"
            )));
        }

        let select_head_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE session_id = ? AND delivery_sequence <= ? \
                   AND (state IN ('pending', 'claimed', 'in_flight', 'acknowledged', 'uncertain') \
                        OR (state = 'reconciled' AND reconciliation_outcome = 'delivered')) \
                 ORDER BY delivery_sequence ASC LIMIT 1"
            ),
        );
        let Some(head_row) = sqlx::query(&select_head_sql)
            .bind(session_id)
            .bind(max_delivery_sequence)
            .fetch_optional(tx.as_mut())
            .await?
        else {
            tx.commit().await?;
            return Ok(None);
        };
        let head = Self::decode(&head_row)?;
        if head.state != SessionDeliveryState::Pending {
            tx.commit().await?;
            return Ok(None);
        }

        // Calculate the deadline after the session lock is acquired, so SQLite
        // lock contention cannot consume the new owner's lease before commit.
        let now = db_now_conn(tx.as_mut()).await?;
        let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
        let claim_sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET state = 'claimed', claim_owner = ?, claim_deadline = ?, \
                 attempt = attempt + 1, last_error = NULL, updated_at = ? \
             WHERE operation_id = ? AND state = 'pending'",
        );
        let claimed = sqlx::query(&claim_sql)
            .bind(owner)
            .bind(&deadline)
            .bind(&now)
            .bind(&head.operation_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if claimed != 1 {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "ordered delivery operation {} changed while being claimed",
                head.operation_id
            )));
        }
        let claimed_row = sqlx::query(&select_head_sql)
            .bind(session_id)
            .bind(max_delivery_sequence)
            .fetch_one(tx.as_mut())
            .await?;
        let operation = Self::decode(&claimed_row)?;
        tx.commit().await?;
        Ok(Some(operation))
    }

    /// Claim a materialization batch whose sequence existed at or before a
    /// caller-captured registration watermark. This lets a newly registered
    /// consumer recover pre-registration work for an already-Running session
    /// without stealing a live request enqueued after registration.
    pub async fn claim_pending_batch_through(
        &self,
        session_id: &str,
        owner: &str,
        ttl_secs: i64,
        max_delivery_sequence: i64,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryOperation>> {
        self.recover_stale_claims().await?;
        let mut tx = self.begin_operation().await?;
        let lock_sql = portable_conn(&mut tx, "UPDATE sessions SET status = status WHERE id = ?");
        sqlx::query(&lock_sql).bind(session_id).execute(&mut *tx).await?;
        let blocked_sql = portable_conn(
            &mut tx,
            "SELECT COUNT(*) AS blocked FROM session_delivery_operations \
             WHERE session_id = ? \
               AND delivery_sequence <= ? \
               AND (state IN ('claimed', 'in_flight', 'acknowledged', 'uncertain') \
                    OR (state = 'reconciled' AND reconciliation_outcome = 'delivered'))",
        );
        let blocked: i64 = sqlx::query(&blocked_sql)
            .bind(session_id)
            .bind(max_delivery_sequence)
            .fetch_one(&mut *tx)
            .await?
            .try_get("blocked")?;
        if blocked != 0 {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        // Session-lock contention is outside the ownership interval. Start
        // every batch lease only after this transaction can actually claim it.
        let now = db_now_conn(tx.as_mut()).await?;
        let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
        let update_sql = portable_conn(
            &mut tx,
            "UPDATE session_delivery_operations SET state = 'claimed', claim_owner = ?, \
             claim_deadline = ?, attempt = attempt + 1, last_error = NULL, updated_at = ? \
             WHERE session_id = ? AND state = 'pending' AND delivery_sequence <= ?",
        );
        sqlx::query(&update_sql)
            .bind(owner)
            .bind(&deadline)
            .bind(&now)
            .bind(session_id)
            .bind(max_delivery_sequence)
            .execute(&mut *tx)
            .await?;
        let select_sql = portable_conn(
            &mut tx,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE session_id = ? AND state = 'claimed' AND claim_owner = ? \
                 ORDER BY delivery_sequence ASC"
            ),
        );
        let rows = sqlx::query(&select_sql)
            .bind(session_id)
            .bind(owner)
            .fetch_all(&mut *tx)
            .await?;
        let operations =
            rows.iter().map(Self::decode).collect::<SessionDeliveryStoreResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(operations)
    }

    async fn claimed_transition(
        &self,
        operation_id: &str,
        owner: &str,
        from: &str,
        set_clause: &str,
        error: Option<&str>,
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_delivery_operations SET {set_clause}, updated_at = ? \
                 WHERE operation_id = ? AND state = ? AND claim_owner = ?"
            ),
        );
        let mut query = sqlx::query(&sql);
        if set_clause.contains("last_error = ?") {
            query = query.bind(error);
        }
        let affected = query
            .bind(&now)
            .bind(operation_id)
            .bind(from)
            .bind(owner)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record the point immediately before invoking the transport.
    pub async fn mark_in_flight(
        &self,
        operation_id: &str,
        owner: &str,
    ) -> SessionDeliveryStoreResult<()> {
        self.claimed_transition(operation_id, owner, "claimed", "state = 'in_flight'", None)
            .await
    }

    /// End a live caller-owned claim before the transport boundary. This is a
    /// known-not-delivered terminal state for automatic recovery; only an
    /// explicit retry of the same stable source operation may re-arm it.
    pub async fn reject_claim_before_transport(
        &self,
        operation_id: &str,
        owner: &str,
        error: &str,
    ) -> SessionDeliveryStoreResult<()> {
        self.claimed_transition(
            operation_id,
            owner,
            "claimed",
            "state = 'rejected', claim_owner = NULL, claim_deadline = NULL, last_error = ?",
            Some(error),
        )
        .await
    }

    /// Renew a pre-send claim without changing its delivery state.
    pub async fn renew_claim(
        &self,
        operation_id: &str,
        owner: &str,
        ttl_secs: i64,
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        if !Self::lock_operation(&mut tx, operation_id).await? {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        let now = db_now_conn(tx.as_mut()).await?;
        let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET claim_deadline = ?, updated_at = ? \
             WHERE operation_id = ? AND state = 'claimed' AND claim_owner = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(&deadline)
            .bind(&now)
            .bind(operation_id)
            .bind(owner)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        tx.commit().await?;
        Ok(())
    }

    /// Extend the lease of an operation this owner holds in flight, while its
    /// transport is still answering (a recorder holding a prompt for the
    /// agent's boundary): without it the lease would lapse and recovery would
    /// take a live delivery for a lost one.
    pub async fn renew_in_flight(
        &self,
        operation_id: &str,
        owner: &str,
        ttl_secs: i64,
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        if !Self::lock_operation(&mut tx, operation_id).await? {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        let now = db_now_conn(tx.as_mut()).await?;
        let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET claim_deadline = ?, updated_at = ? \
             WHERE operation_id = ? AND state = 'in_flight' AND claim_owner = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(&deadline)
            .bind(&now)
            .bind(operation_id)
            .bind(owner)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        tx.commit().await?;
        Ok(())
    }

    /// Try to enter the transport boundary only when this operation is the
    /// oldest unresolved input for its session. Live requests are preclaimed
    /// atomically at enqueue, so this ordered transition serializes those
    /// claims without exposing them to a registration recovery drain.
    pub async fn mark_in_flight_if_ordered(
        &self,
        operation_id: &str,
        owner: &str,
        ttl_secs: i64,
    ) -> SessionDeliveryStoreResult<bool> {
        let mut tx = self.begin_operation().await?;
        if !Self::lock_operation(&mut tx, operation_id).await? {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        let now = db_now_conn(tx.as_mut()).await?;
        let deadline = db_now_plus_conn(tx.as_mut(), ttl_secs).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations AS target \
             SET state = 'in_flight', claim_deadline = ?, updated_at = ? \
             WHERE operation_id = ? AND state = 'claimed' AND claim_owner = ? \
               AND NOT EXISTS ( \
                   SELECT 1 FROM session_delivery_operations earlier \
                    WHERE earlier.session_id = target.session_id \
                      AND earlier.delivery_sequence < target.delivery_sequence \
                      AND (earlier.state IN \
                          ('pending', 'claimed', 'in_flight', 'acknowledged', 'uncertain') \
                           OR (earlier.state = 'reconciled' \
                               AND earlier.reconciliation_outcome = 'delivered')) \
               )",
        );
        let entered = sqlx::query(&sql)
            .bind(&deadline)
            .bind(&now)
            .bind(operation_id)
            .bind(owner)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(entered)
    }

    /// Record what confirmed `operation_id`'s delivery
    /// ([`SessionDeliveryOperation::delivery_evidence`]), whatever its state.
    pub async fn record_delivery_evidence(
        &self,
        operation_id: &str,
        evidence: &str,
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET delivery_evidence = ?, updated_at = ? WHERE operation_id = ?",
        );
        sqlx::query(&sql)
            .bind(evidence)
            .bind(&now)
            .bind(operation_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record that the agent started the turn `operation_id` submitted, as
    /// `session_id`'s recorder saw it: once, and only for an operation of that
    /// session confirmed at the prompt boundary. Returns whether it recorded.
    pub async fn mark_processed(
        &self,
        session_id: &str,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<bool> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET processed_at = ?, updated_at = ? \
             WHERE operation_id = ? AND session_id = ? AND processed_at IS NULL \
               AND delivery_evidence = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(operation_id)
            .bind(session_id)
            .bind(DELIVERY_EVIDENCE_BOUNDARY)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected == 1)
    }

    /// Record that `session_id`'s agent retrieved the message of
    /// `operation_id`, delivered on its notification channel
    /// ([`DELIVERY_EVIDENCE_CHANNEL`]), with `ah session delivery`: the
    /// message is processed. Once, and only for an operation of that session
    /// delivered on the channel. Returns whether it recorded.
    pub async fn mark_retrieved(
        &self,
        session_id: &str,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<bool> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET processed_at = ?, updated_at = ? \
             WHERE operation_id = ? AND session_id = ? AND processed_at IS NULL \
               AND delivery_evidence = ? AND state = 'delivered'",
        );
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(operation_id)
            .bind(session_id)
            .bind(DELIVERY_EVIDENCE_CHANNEL)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected == 1)
    }

    /// Persist a positive downstream acknowledgement. Finalization is a
    /// separate retryable DB-only step.
    pub async fn mark_acknowledged(
        &self,
        operation_id: &str,
        owner: &str,
    ) -> SessionDeliveryStoreResult<()> {
        self.acknowledge(operation_id, owner, None).await
    }

    /// [`Self::mark_acknowledged`], recording `evidence` in the same write.
    /// For a route whose evidence **is** the delivery (a message delivered on
    /// the session's notification channel, [`DELIVERY_EVIDENCE_CHANNEL`],
    /// is published as a pointer only because the row says so): the row is
    /// never acknowledged without it.
    pub async fn mark_acknowledged_with_evidence(
        &self,
        operation_id: &str,
        owner: &str,
        evidence: &str,
    ) -> SessionDeliveryStoreResult<()> {
        self.acknowledge(operation_id, owner, Some(evidence)).await
    }

    async fn acknowledge(
        &self,
        operation_id: &str,
        owner: &str,
        evidence: Option<&str>,
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations \
             SET state = 'acknowledged', transport_acked_at = ?, claim_owner = NULL, \
                 claim_deadline = NULL, last_error = NULL, \
                 delivery_evidence = COALESCE(?, delivery_evidence), updated_at = ? \
             WHERE operation_id = ? AND state = 'in_flight' AND claim_owner = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(evidence)
            .bind(&now)
            .bind(operation_id)
            .bind(owner)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::ClaimLost {
                operation_id: operation_id.to_string(),
                owner: owner.to_string(),
            });
        }
        tx.commit().await?;
        Ok(())
    }

    /// An explicit consumer rejection is known-not-delivered and remains
    /// retryable under the same stable operation id.
    pub async fn mark_rejected(
        &self,
        operation_id: &str,
        owner: &str,
        error: &str,
    ) -> SessionDeliveryStoreResult<()> {
        self.claimed_transition(
            operation_id,
            owner,
            "in_flight",
            "state = 'rejected', claim_owner = NULL, claim_deadline = NULL, last_error = ?",
            Some(error),
        )
        .await
    }

    /// Quarantine an ambiguous outcome so no worker can silently redeliver it.
    pub async fn mark_uncertain(
        &self,
        operation_id: &str,
        owner: &str,
        error: &str,
    ) -> SessionDeliveryStoreResult<()> {
        self.claimed_transition(
            operation_id,
            owner,
            "in_flight",
            "state = 'uncertain', claim_owner = NULL, claim_deadline = NULL, last_error = ?",
            Some(error),
        )
        .await
    }

    /// Replace the eventual history projection before finalization. The input
    /// payload and operation identity remain immutable; this only adds lifecycle
    /// records emitted after the pre-route durable enqueue.
    pub async fn replace_events(
        &self,
        operation_id: &str,
        owner: &str,
        events: &[SessionDeliveryEvent],
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let events_json = serde_json::to_string(events)?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations SET events_json = ?, updated_at = ? \
             WHERE operation_id = ? AND state = 'claimed' AND claim_owner = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(events_json)
            .bind(&now)
            .bind(operation_id)
            .bind(owner)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "operation {operation_id} is not in a pre-transport state owned by {owner}"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Resolve an ambiguous operation from external evidence.  A delivered
    /// resolution proceeds to DB-only finalization; a not-delivered resolution
    /// makes the same operation safely claimable again.
    pub async fn reconcile(
        &self,
        operation_id: &str,
        session_id: &str,
        org_id: &str,
        delivered: bool,
        detail: &str,
        actor: &str,
    ) -> SessionDeliveryStoreResult<SessionDeliveryOperation> {
        if operation_id.is_empty()
            || operation_id.len() > 128
            || !operation_id.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
            })
        {
            return Err(SessionDeliveryStoreError::Invalid(
                "delivery operation id must contain 1-128 ASCII identifier characters".to_string(),
            ));
        }
        if detail.trim().is_empty() || detail.len() > 4_096 {
            return Err(SessionDeliveryStoreError::Invalid(
                "reconciliation evidence must contain 1-4096 UTF-8 bytes".to_string(),
            ));
        }
        if actor.trim().is_empty() || actor.len() > 256 {
            return Err(SessionDeliveryStoreError::Invalid(
                "reconciliation actor must contain 1-256 UTF-8 bytes".to_string(),
            ));
        }
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let outcome = if delivered {
            "delivered"
        } else {
            "not_delivered"
        };
        let sql = portable_conn(
            &mut tx,
            "UPDATE session_delivery_operations \
             SET state = 'reconciled', reconciliation_outcome = ?, last_error = ?, updated_at = ? \
             WHERE operation_id = ? AND session_id = ? AND org_id = ? AND state = 'uncertain'",
        );
        let affected = sqlx::query(&sql)
            .bind(outcome)
            .bind(detail)
            .bind(&now)
            .bind(operation_id)
            .bind(session_id)
            .bind(org_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "operation {operation_id} is not uncertain"
            )));
        }

        // The operator decision and its evidence are security-sensitive. Keep
        // the state transition and audit record in one database transaction so
        // neither can exist without the other, including under injected DB
        // failures. PostgreSQL stores org ids and details in typed columns;
        // SQLite stores their portable text encodings.
        let is_postgres = conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let details_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let details = serde_json::json!({
            "action": "session_delivery_reconcile",
            "actor": actor,
            "operation_id": operation_id,
            "session_id": session_id,
            "org_id": org_id,
            "outcome": outcome,
            "evidence": detail,
        })
        .to_string();
        let audit_sql = portable_conn(
            &mut tx,
            &format!(
                "INSERT INTO audit_events \
                 (org_id, session_id, timestamp, event_type, path, operation, pid, \
                  allowed, reason, details) \
                 VALUES ({org_expression}, ?, ?, 'api_access', ?, 'reconcile', 0, ?, NULL, \
                         {details_expression})"
            ),
        );
        sqlx::query(&audit_sql)
            .bind(org_id)
            .bind(session_id)
            .bind(chrono::Utc::now().timestamp())
            .bind(format!("session-delivery:{operation_id}"))
            .bind(true)
            .bind(details)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.get_for_session(operation_id, session_id, org_id)
            .await?
            .ok_or_else(|| SessionDeliveryStoreError::NotFound(operation_id.to_string()))
    }

    /// Return the oldest operation that still requires automatic work.
    /// Materializers use this to consume the shared inbox strictly in sequence.
    /// Known-not-delivered `rejected` and reconciled operations are excluded:
    /// only an explicit stable-id retry may re-arm those operations.
    pub async fn next_unresolved_for_session(
        &self,
        session_id: &str,
    ) -> SessionDeliveryStoreResult<Option<SessionDeliveryOperation>> {
        self.next_unresolved_for_session_through(session_id, i64::MAX).await
    }

    /// Watermark-bounded variant of [`Self::next_unresolved_for_session`].
    pub async fn next_unresolved_for_session_through(
        &self,
        session_id: &str,
        max_delivery_sequence: i64,
    ) -> SessionDeliveryStoreResult<Option<SessionDeliveryOperation>> {
        self.recover_stale_claims().await?;
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE session_id = ? \
                   AND (state IN ('pending', 'claimed', 'in_flight', 'acknowledged', 'uncertain') \
                        OR (state = 'reconciled' AND reconciliation_outcome = 'delivered')) \
                   AND delivery_sequence <= ? \
                 ORDER BY delivery_sequence ASC LIMIT 1"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(max_delivery_sequence)
            .fetch_optional(tx.as_mut())
            .await?;
        let operation = row.as_ref().map(Self::decode).transpose()?;
        tx.commit().await?;
        Ok(operation)
    }

    /// Highest durable sequence visible at a registration boundary.
    pub async fn delivery_sequence_watermark(
        &self,
        session_id: &str,
    ) -> SessionDeliveryStoreResult<i64> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT COALESCE(MAX(delivery_sequence), 0) AS watermark \
             FROM session_delivery_operations WHERE session_id = ?",
        );
        let watermark = sqlx::query(&sql)
            .bind(session_id)
            .fetch_one(tx.as_mut())
            .await?
            .try_get("watermark")?;
        tx.commit().await?;
        Ok(watermark)
    }

    /// Ordered operation snapshot used by the single session materializer.
    pub async fn list_for_session(
        &self,
        session_id: &str,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryOperation>> {
        self.recover_stale_claims().await?;
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE session_id = ? ORDER BY delivery_sequence ASC"
            ),
        );
        let rows = sqlx::query(&sql).bind(session_id).fetch_all(tx.as_mut()).await?;
        let operations =
            rows.iter().map(Self::decode).collect::<SessionDeliveryStoreResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(operations)
    }

    /// Read delivered input without recovering claims or changing delivery state.
    /// Both the explicit organization predicate and the request transaction's
    /// tenant context apply; background/local callers keep the same isolation.
    pub async fn list_delivered_for_session(
        &self,
        session_id: &str,
        org_id: &str,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryOperation>> {
        if self.org_id.as_deref().is_some_and(|scoped_org| scoped_org != org_id) {
            return Err(SessionDeliveryStoreError::Invalid(
                "delivered input organization differs from request scope".into(),
            ));
        }
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE session_id = ? AND org_id = ? AND state = 'delivered' \
                 ORDER BY delivery_sequence ASC"
            ),
        );
        let rows = sqlx::query(&sql).bind(session_id).bind(org_id).fetch_all(tx.as_mut()).await?;
        let operations =
            rows.iter().map(Self::decode).collect::<SessionDeliveryStoreResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(operations)
    }

    /// Delivered operations whose secondary cache/AHR projection has not yet
    /// completed. A startup worker replays these without invoking transport.
    pub async fn list_unprojected_delivered(
        &self,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryOperation>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE state = 'delivered' AND projection_completed_at IS NULL \
                 ORDER BY session_id, delivery_sequence"
            ),
        );
        let rows = sqlx::query(&sql).fetch_all(tx.as_mut()).await?;
        let operations =
            rows.iter().map(Self::decode).collect::<SessionDeliveryStoreResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(operations)
    }

    /// Load operations whose transport outcome is already positive and whose
    /// remaining work is transaction-local SQL finalization. Background
    /// recovery may process these without any writer, subscriber, or transport.
    pub async fn list_ready_to_finalize(
        &self,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryOperation>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_delivery_operations \
                 WHERE state = 'acknowledged' \
                    OR (state = 'reconciled' AND reconciliation_outcome = 'delivered') \
                 ORDER BY session_id, delivery_sequence"
            ),
        );
        let rows = sqlx::query(&sql).fetch_all(tx.as_mut()).await?;
        let operations =
            rows.iter().map(Self::decode).collect::<SessionDeliveryStoreResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(operations)
    }

    /// Load the canonical SQL cursor for each event finalized by an operation.
    pub async fn projection_events(
        &self,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<Vec<SessionDeliveryProjectionEvent>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT seq, kind, payload FROM session_events \
             WHERE delivery_operation_id = ? ORDER BY delivery_event_index ASC",
        );
        let rows = sqlx::query(&sql).bind(operation_id).fetch_all(tx.as_mut()).await?;
        let events = rows
            .iter()
            .map(|row| {
                Ok(SessionDeliveryProjectionEvent {
                    sequence: row.try_get("seq")?,
                    event: SessionDeliveryEvent {
                        kind: row.try_get("kind")?,
                        payload: row.try_get::<Option<String>, _>("payload")?.ok_or_else(|| {
                            SessionDeliveryStoreError::Invalid(format!(
                                "delivery event for operation {operation_id} has no payload"
                            ))
                        })?,
                    },
                })
            })
            .collect::<SessionDeliveryStoreResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(events)
    }

    /// Mark secondary projection complete after every event succeeds. Repeating
    /// the checkpoint is harmless and never changes delivery state.
    pub async fn mark_projection_completed(
        &self,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<()> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_delivery_operations SET projection_completed_at = ?, updated_at = ? \
             WHERE operation_id = ? AND state = 'delivered'",
        );
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(operation_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "operation {operation_id} is not delivered"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Atomically publish `running` only if the materializer's durable inbox is
    /// empty. Enqueue takes the same session-row write lock, closing the
    /// queue-during-activation race.
    pub async fn activate_session_if_queue_empty(
        &self,
        session_id: &str,
    ) -> SessionDeliveryStoreResult<bool> {
        let mut tx = self.begin_operation().await?;
        let lock_sql = portable_conn(&mut tx, "UPDATE sessions SET status = status WHERE id = ?");
        let locked =
            sqlx::query(&lock_sql).bind(session_id).execute(&mut *tx).await?.rows_affected();
        if locked == 0 {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "session {session_id} disappeared during activation"
            )));
        }
        let pending_sql = portable_conn(
            &mut tx,
            "SELECT COUNT(*) AS pending FROM session_delivery_operations \
             WHERE session_id = ? \
               AND (state IN ('pending', 'claimed', 'in_flight', 'acknowledged', 'uncertain') \
                    OR (state = 'reconciled' AND reconciliation_outcome = 'delivered'))",
        );
        let pending: i64 = sqlx::query(&pending_sql)
            .bind(session_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get("pending")?;
        if pending != 0 {
            tx.commit().await?;
            return Ok(false);
        }
        let update_sql = portable_conn(
            &mut tx,
            "UPDATE sessions SET status = 'running' WHERE id = ? AND status = 'resuming'",
        );
        let activated = sqlx::query(&update_sql)
            .bind(session_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(activated)
    }

    /// Append one secondary delivery projection with a stable identity.
    ///
    /// Parent-session fan-out is not part of the source operation's atomic
    /// finalization because its targets come from the session DAG. This method
    /// gives each such target the same durable idempotency boundary as the
    /// primary history: a crash after the SQL commit can replay without
    /// inserting another row, while a changed payload for the same projection
    /// identity is rejected.
    pub async fn append_projection_event_once(
        &self,
        session_id: &str,
        projection_id: &str,
        projection_event_index: i64,
        event: &SessionDeliveryEvent,
    ) -> SessionDeliveryStoreResult<i64> {
        if projection_event_index < 0 {
            return Err(SessionDeliveryStoreError::Invalid(
                "delivery projection event index must be non-negative".to_string(),
            ));
        }

        for _ in 0..16 {
            let mut tx = self.begin_operation().await?;
            // Write-lock before reading on SQLite, for the reason `finalize`
            // gives: this transaction reads, then inserts.
            if !conn_is_postgres(&mut tx) {
                let lock_sql =
                    portable_conn(&mut tx, "UPDATE sessions SET status = status WHERE id = ?");
                sqlx::query(&lock_sql).bind(session_id).execute(&mut *tx).await?;
            }
            let existing_sql = portable_conn(
                &mut tx,
                "SELECT session_id, seq, kind, payload FROM session_events \
                 WHERE delivery_operation_id = ? AND delivery_event_index = ?",
            );
            if let Some(existing) = sqlx::query(&existing_sql)
                .bind(projection_id)
                .bind(projection_event_index)
                .fetch_optional(&mut *tx)
                .await?
            {
                let existing_session_id: String = existing.try_get("session_id")?;
                let sequence: i64 = existing.try_get("seq")?;
                let existing_kind: String = existing.try_get("kind")?;
                let existing_payload: Option<String> = existing.try_get("payload")?;
                if existing_session_id != session_id
                    || existing_kind != event.kind
                    || existing_payload.as_deref() != Some(event.payload.as_str())
                {
                    let _ = tx.rollback().await;
                    return Err(SessionDeliveryStoreError::Invalid(format!(
                        "delivery projection {projection_id} event index \
                         {projection_event_index} conflicts with durable history"
                    )));
                }
                tx.commit().await?;
                return Ok(sequence);
            }

            let now = db_now_conn(tx.as_mut()).await?;
            let next_sql = portable_conn(
                &mut tx,
                "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM session_events \
                 WHERE session_id = ?",
            );
            let next: i64 = sqlx::query(&next_sql)
                .bind(session_id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("next")?;
            let insert_sql = portable_conn(
                &mut tx,
                "INSERT INTO session_events \
                 (session_id, seq, kind, payload, created_at, delivery_operation_id, \
                  delivery_event_index) VALUES (?, ?, ?, ?, ?, ?, ?)",
            );
            match sqlx::query(&insert_sql)
                .bind(session_id)
                .bind(next)
                .bind(&event.kind)
                .bind(&event.payload)
                .bind(&now)
                .bind(projection_id)
                .bind(projection_event_index)
                .execute(&mut *tx)
                .await
            {
                Ok(_) => {
                    // The workspace feed's session producer (EP17).
                    crate::workspace_feed::mirror_session_event(
                        &mut tx,
                        session_id,
                        next,
                        &event.kind,
                        Some(&event.payload),
                        &now,
                    )
                    .await?;
                    // A hook error drops `tx`, which rolls the insert back.
                    crate::session_events::run_hook(
                        self.hook.as_ref(),
                        &mut tx,
                        crate::AppendedSessionEvent {
                            session_id,
                            seq: next,
                            kind: &event.kind,
                            payload: Some(&event.payload),
                        },
                    )
                    .await?;
                    tx.commit().await?;
                    return Ok(next);
                }
                Err(error) => {
                    let _ = tx.rollback().await;
                    let message = error.to_string();
                    if message.contains("session_events")
                        && (message.contains("UNIQUE constraint failed")
                            || message.contains("duplicate key"))
                    {
                        continue;
                    }
                    return Err(error.into());
                }
            }
        }

        Err(SessionDeliveryStoreError::Invalid(format!(
            "delivery projection {projection_id} could not allocate a stable event sequence"
        )))
    }

    /// Atomically project delivered history, complete the source object, and
    /// mark the operation delivered. Repeating this after a lost DB response is
    /// idempotent through `(delivery_operation_id, delivery_event_index)`.
    pub async fn finalize(
        &self,
        operation_id: &str,
    ) -> SessionDeliveryStoreResult<SessionDeliveryFinalization> {
        let operation = self
            .get(operation_id)
            .await?
            .ok_or_else(|| SessionDeliveryStoreError::NotFound(operation_id.to_string()))?;
        if operation.state == SessionDeliveryState::Delivered {
            return Ok(SessionDeliveryFinalization {
                operation,
                newly_finalized: false,
            });
        }
        let reconciled_delivered = operation.state == SessionDeliveryState::Reconciled
            && operation.reconciliation_outcome.as_deref() == Some("delivered");
        if operation.state != SessionDeliveryState::Acknowledged && !reconciled_delivered {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "operation {operation_id} cannot finalize from {}",
                operation.state.as_str()
            )));
        }
        operation.completion.validate()?;

        let mut tx = self.begin_operation().await?;
        let is_postgres = conn_is_postgres(&mut tx);
        // On SQLite a `SELECT` takes no lock: a deferred transaction that reads
        // first holds a snapshot, and if another connection commits before this
        // one's first write, that write fails at once with "database is locked"
        // (`SQLITE_BUSY`), which `busy_timeout` cannot wait out
        // (<https://www.sqlite.org/isolation.html>). Taking the write lock with
        // the no-op update first makes a concurrent writer a wait instead.
        if !is_postgres && !Self::lock_operation(&mut tx, operation_id).await? {
            let _ = tx.rollback().await;
            return Err(SessionDeliveryStoreError::NotFound(
                operation_id.to_string(),
            ));
        }
        let now = db_now_conn(tx.as_mut()).await?;
        let lock_sql = portable_conn(
            &mut tx,
            if is_postgres {
                "SELECT operation_id FROM session_delivery_operations \
                 WHERE operation_id = ? FOR UPDATE"
            } else {
                "SELECT operation_id FROM session_delivery_operations WHERE operation_id = ?"
            },
        );
        sqlx::query(&lock_sql).bind(operation_id).fetch_one(&mut *tx).await?;

        // A peer may have finalized after our optimistic read but before this
        // transaction acquired the row lock. Re-check under the lock so a lost
        // response or concurrent DB-only retry is an idempotent success rather
        // than a spurious source-reservation error.
        let state_sql = portable_conn(
            &mut tx,
            "SELECT state FROM session_delivery_operations WHERE operation_id = ?",
        );
        let locked_state: String = sqlx::query(&state_sql)
            .bind(operation_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get("state")?;
        if locked_state == "delivered" {
            tx.commit().await?;
            let operation = self
                .get(operation_id)
                .await?
                .ok_or_else(|| SessionDeliveryStoreError::NotFound(operation_id.to_string()))?;
            return Ok(SessionDeliveryFinalization {
                operation,
                newly_finalized: false,
            });
        }

        for (index, event) in operation.events.iter().enumerate() {
            let existing_sql = portable_conn(
                &mut tx,
                "SELECT session_id, kind, payload FROM session_events \
                 WHERE delivery_operation_id = ? AND delivery_event_index = ?",
            );
            let existing = sqlx::query(&existing_sql)
                .bind(operation_id)
                .bind(index as i64)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(existing) = existing {
                let existing_session_id: String = existing.try_get("session_id")?;
                let existing_kind: String = existing.try_get("kind")?;
                let existing_payload: Option<String> = existing.try_get("payload")?;
                if existing_session_id != operation.session_id
                    || existing_kind != event.kind
                    || existing_payload.as_deref() != Some(event.payload.as_str())
                {
                    return Err(SessionDeliveryStoreError::Invalid(format!(
                        "operation {operation_id} event index {index} conflicts with durable history"
                    )));
                }
                continue;
            }
            let next_sql = portable_conn(
                &mut tx,
                "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM session_events \
                 WHERE session_id = ?",
            );
            let next: i64 = sqlx::query(&next_sql)
                .bind(&operation.session_id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("next")?;
            let insert_sql = portable_conn(
                &mut tx,
                "INSERT INTO session_events \
                 (session_id, seq, kind, payload, created_at, delivery_operation_id, \
                  delivery_event_index) VALUES (?, ?, ?, ?, ?, ?, ?)",
            );
            sqlx::query(&insert_sql)
                .bind(&operation.session_id)
                .bind(next)
                .bind(&event.kind)
                .bind(&event.payload)
                .bind(&now)
                .bind(operation_id)
                .bind(index as i64)
                .execute(&mut *tx)
                .await?;
            // The workspace feed's session producer (EP17): a resume the
            // delivery caused reaches the workspace log with its history.
            crate::workspace_feed::mirror_session_event(
                &mut tx,
                &operation.session_id,
                next,
                &event.kind,
                Some(&event.payload),
                &now,
            )
            .await?;
            // Inside the finalization's transaction: a hook error fails the
            // finalization, and nothing of it is kept.
            crate::session_events::run_hook(
                self.hook.as_ref(),
                &mut tx,
                crate::AppendedSessionEvent {
                    session_id: &operation.session_id,
                    seq: next,
                    kind: &event.kind,
                    payload: Some(&event.payload),
                },
            )
            .await?;
        }

        match &operation.completion {
            SessionDeliveryCompletion::Direct => {}
            SessionDeliveryCompletion::Suggestion {
                suggestion_id,
                decided_by,
                edited_body,
                decided_at,
                audit_events,
            } => {
                let sql = portable_conn(
                    &mut tx,
                    "UPDATE session_suggestions SET status = 'approved', decided_by = ?, \
                     edited_body = ?, decided_at = ? \
                     WHERE id = ? AND org_id = ? AND status = 'pending' \
                       AND delivery_operation_id = ?",
                );
                let affected = sqlx::query(&sql)
                    .bind(decided_by)
                    .bind(edited_body)
                    .bind(decided_at)
                    .bind(suggestion_id)
                    .bind(&operation.org_id)
                    .bind(operation_id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if affected != 1 {
                    return Err(SessionDeliveryStoreError::Invalid(format!(
                        "suggestion {suggestion_id} lost operation reservation before finalize"
                    )));
                }

                // Acknowledgement recovery may run without the originating
                // HTTP handler. Commit every approval audit beside the source
                // transition and canonical history so success cannot become
                // visible without its security record (or vice versa). The
                // operation row lock makes finalization replay exactly once.
                for audit in audit_events {
                    let is_postgres = conn_is_postgres(tx.as_mut());
                    let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
                    let details_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
                    let audit_sql = portable_conn(
                        &mut tx,
                        &format!(
                            "INSERT INTO audit_events \
                             (org_id, session_id, timestamp, event_type, path, operation, pid, \
                              allowed, reason, details) \
                             VALUES ({org_expression}, ?, ?, 'api_access', ?, ?, 0, ?, NULL, \
                                     {details_expression})"
                        ),
                    );
                    sqlx::query(&audit_sql)
                        .bind(&operation.org_id)
                        .bind(&operation.session_id)
                        .bind(decided_at)
                        .bind(format!("{}:{suggestion_id}", audit.action))
                        .bind(&audit.action)
                        .bind(true)
                        .bind(serde_json::to_string(&audit.details)?)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            SessionDeliveryCompletion::Feedback {
                feedback_id,
                response_json,
                response_comment,
                responder_user_id,
            } => {
                let is_postgres = conn_is_postgres(tx.as_mut());
                let response_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
                let timestamp_expression = if is_postgres {
                    "CAST(? AS TIMESTAMPTZ)"
                } else {
                    "?"
                };
                let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
                let sql = portable_conn(
                    &mut tx,
                    &format!(
                        "UPDATE feedback_requests SET status = 'answered', \
                         response = {response_expression}, response_comment = ?, \
                         responder_user_id = ?, updated_at = {timestamp_expression}, \
                         answered_at = {timestamp_expression} \
                         WHERE id = ? AND org_id = {org_expression} AND status = 'pending' \
                           AND delivery_operation_id = ?"
                    ),
                );
                let affected = sqlx::query(&sql)
                    .bind(response_json)
                    .bind(response_comment)
                    .bind(responder_user_id)
                    .bind(&now)
                    .bind(&now)
                    .bind(feedback_id)
                    .bind(&operation.org_id)
                    .bind(operation_id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if affected != 1 {
                    return Err(SessionDeliveryStoreError::Invalid(format!(
                        "feedback request {feedback_id} lost operation reservation before finalize"
                    )));
                }
            }
        }

        let state_update_sql = portable_conn(
            &mut tx,
            "UPDATE session_delivery_operations SET state = 'delivered', claim_owner = NULL, \
             claim_deadline = NULL, updated_at = ? WHERE operation_id = ? \
               AND (state = 'acknowledged' OR \
                    (state = 'reconciled' AND reconciliation_outcome = 'delivered'))",
        );
        let affected = sqlx::query(&state_update_sql)
            .bind(&now)
            .bind(operation_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(SessionDeliveryStoreError::Invalid(format!(
                "operation {operation_id} changed while finalizing"
            )));
        }
        tx.commit().await?;

        let operation = self
            .get(operation_id)
            .await?
            .ok_or_else(|| SessionDeliveryStoreError::NotFound(operation_id.to_string()))?;
        Ok(SessionDeliveryFinalization {
            operation,
            newly_finalized: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use sqlx::Row;

    use super::*;
    use crate::{
        CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestStore,
        FeedbackType, NewSessionSuggestion, PoolConfig, SessionSuggestionStore, TaskId, TaskStore,
        TenantContext,
    };

    struct FailureLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-local-db-session-delivery-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create session delivery test log");
            Self { path, file }
        }

        fn record(&mut self, value: impl std::fmt::Display) {
            writeln!(self.file, "{value}").expect("write session delivery test log");
        }
    }

    impl Drop for FailureLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    async fn seed_session(pool: &AnyPool, session_id: &str, status: &str) {
        let org_value = if crate::db_time::backend_is_postgres(pool)
            .await
            .expect("detect session fixture backend")
        {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let sql = portable(
            pool,
            &format!(
                "INSERT INTO sessions (id, status, started_at, org_id) \
                 VALUES (?, ?, ?, {org_value})"
            ),
        )
        .await
        .expect("prepare session fixture insert");
        sqlx::query(&sql)
            .bind(session_id)
            .bind(status)
            .bind("2026-09-09T00:00:00Z")
            .bind(TenantContext::default().org_id().as_str())
            .execute(pool)
            .await
            .expect("insert session fixture");
    }

    fn direct_delivery(operation_id: &str, session_id: &str) -> NewSessionDelivery {
        NewSessionDelivery {
            operation_id: operation_id.to_string(),
            session_id: session_id.to_string(),
            org_id: TenantContext::default().org_id().as_str().to_string(),
            message: "continue safely".to_string(),
            idempotency_key: "direct:continue safely".to_string(),
            events: vec![SessionDeliveryEvent {
                kind: "log".to_string(),
                payload: "{}".to_string(),
            }],
            completion: SessionDeliveryCompletion::Direct,
        }
    }

    fn approval_audits(actor: &str, originator: &str) -> Vec<SessionDeliveryAuditEvent> {
        vec![SessionDeliveryAuditEvent {
            action: "suggest:approve".to_string(),
            details: serde_json::json!({
                "actor": actor,
                "approver": actor,
                "originator": originator,
                "edited": false,
            }),
        }]
    }

    async fn expire_claim(pool: &AnyPool, operation_id: &str) {
        let sql = portable(
            pool,
            "UPDATE session_delivery_operations SET claim_deadline = ? WHERE operation_id = ?",
        )
        .await
        .expect("prepare claim expiry update");
        sqlx::query(&sql)
            .bind("1970-01-01T00:00:00Z")
            .bind(operation_id)
            .execute(pool)
            .await
            .expect("expire operation claim");
    }

    async fn exercise_crash_recovery(pool: &AnyPool, log: &mut FailureLog, suffix: &str) {
        let session_id = format!("delivery-session-{suffix}-{}", uuid::Uuid::new_v4());
        let operation_id = format!("delivery-operation-{suffix}-{}", uuid::Uuid::new_v4());
        seed_session(pool, &session_id, "paused").await;
        let store = SessionDeliveryStore::new(pool);
        let enqueued = store
            .enqueue(&direct_delivery(&operation_id, &session_id))
            .await
            .expect("enqueue durable delivery");
        let status_sql = portable(pool, "SELECT status FROM sessions WHERE id = ?")
            .await
            .expect("prepare session status query");
        let reserved_status: String = sqlx::query(&status_sql)
            .bind(&session_id)
            .fetch_one(pool)
            .await
            .expect("read reserved session status")
            .try_get("status")
            .expect("decode session status");

        let pre_send = store
            .claim(&operation_id, "worker-before-send", 30)
            .await
            .expect("claim before send");
        expire_claim(pool, &operation_id).await;
        let recovered_pre_send =
            store.recover_stale_claims().await.expect("recover pre-send claim");
        let retry = store
            .claim(&operation_id, "worker-after-restart", 30)
            .await
            .expect("retry recovered pre-send claim");
        store
            .mark_in_flight(&operation_id, "worker-after-restart")
            .await
            .expect("mark operation in flight");
        expire_claim(pool, &operation_id).await;
        let recovered_in_flight =
            store.recover_stale_claims().await.expect("quarantine stale in-flight claim");
        let quarantined = store
            .claim(&operation_id, "blind-retry", 30)
            .await
            .expect("inspect quarantined operation");
        store
            .reconcile(
                &operation_id,
                &session_id,
                TenantContext::default().org_id().as_str(),
                false,
                "consumer proves operation absent",
                "test-operator",
            )
            .await
            .expect("reconcile not delivered");
        let reconciled_retry = store
            .claim(&operation_id, "explicit-retry", 30)
            .await
            .expect("claim reconciled operation");
        store
            .mark_in_flight(&operation_id, "explicit-retry")
            .await
            .expect("mark explicit retry in flight");
        store
            .mark_rejected(
                &operation_id,
                "explicit-retry",
                "consumer rejected before apply",
            )
            .await
            .expect("record explicit rejection");
        let rejection_retry = store
            .claim(&operation_id, "rejection-retry", 30)
            .await
            .expect("retry explicit rejection");
        store
            .mark_in_flight(&operation_id, "rejection-retry")
            .await
            .expect("mark final attempt in flight");
        store
            .mark_acknowledged(&operation_id, "rejection-retry")
            .await
            .expect("persist consumer acknowledgement");

        // A new store instance models server restart: it performs DB-only
        // finalization and must never offer the acknowledged operation again.
        let restarted = SessionDeliveryStore::new(pool);
        let finalized = restarted.finalize(&operation_id).await.expect("finalize after restart");
        let replay = restarted.finalize(&operation_id).await.expect("idempotent finalize replay");

        // A reconciliation that proves delivery must become a DB-only
        // finalization, and it must fence later queue entries until that
        // projection commits. It may never fall through as an unclaimable
        // `reconciled` head while a batch skips ahead.
        let reconciled_delivered_id =
            format!("delivery-reconciled-{suffix}-{}", uuid::Uuid::new_v4());
        let later_id = format!("delivery-later-{suffix}-{}", uuid::Uuid::new_v4());
        restarted
            .enqueue(&direct_delivery(&reconciled_delivered_id, &session_id))
            .await
            .expect("enqueue reconciliation fixture");
        restarted
            .enqueue(&direct_delivery(&later_id, &session_id))
            .await
            .expect("enqueue later ordered fixture");
        restarted
            .claim(&reconciled_delivered_id, "reconcile-worker", 30)
            .await
            .expect("claim reconciliation fixture");
        restarted
            .mark_in_flight(&reconciled_delivered_id, "reconcile-worker")
            .await
            .expect("mark reconciliation fixture in flight");
        expire_claim(pool, &reconciled_delivered_id).await;
        restarted
            .recover_stale_claims()
            .await
            .expect("quarantine reconciliation fixture");
        restarted
            .reconcile(
                &reconciled_delivered_id,
                &session_id,
                TenantContext::default().org_id().as_str(),
                true,
                "consumer proves stable id was applied",
                "test-operator",
            )
            .await
            .expect("reconcile delivered fixture");
        let reconciled_finalize = restarted
            .claim(&reconciled_delivered_id, "restart-finalizer", 30)
            .await
            .expect("inspect delivered reconciliation after restart");
        let fenced_batch = restarted
            .claim_pending_batch(&session_id, "skip-ahead-worker", 30)
            .await
            .expect("inspect queue behind delivered reconciliation");
        restarted
            .finalize(&reconciled_delivered_id)
            .await
            .expect("finalize delivered reconciliation without transport");
        let later_batch = restarted
            .claim_pending_batch(&session_id, "later-worker", 30)
            .await
            .expect("claim later operation after reconciliation finalizes");
        let event_count_sql = portable(
            pool,
            "SELECT COUNT(*) AS count FROM session_events WHERE delivery_operation_id = ?",
        )
        .await
        .expect("prepare event count query");
        let event_count: i64 = sqlx::query(&event_count_sql)
            .bind(&operation_id)
            .fetch_one(pool)
            .await
            .expect("count finalized events")
            .try_get("count")
            .expect("decode event count");

        // A definitive rejection remains available to an explicit stable-id
        // retry, but automatic restart/registration drains must leave it alone.
        // Later newly queued work may proceed because the rejected operation is
        // known not to have reached the consumer.
        let rejection_session = format!("rejected-session-{suffix}-{}", uuid::Uuid::new_v4());
        let rejected_id = format!("rejected-operation-{suffix}-{}", uuid::Uuid::new_v4());
        let after_rejection_id = format!("after-rejection-{suffix}-{}", uuid::Uuid::new_v4());
        seed_session(pool, &rejection_session, "running").await;
        restarted
            .enqueue(&direct_delivery(&rejected_id, &rejection_session))
            .await
            .expect("enqueue rejection fixture");
        restarted
            .claim(&rejected_id, "rejecting-worker", 30)
            .await
            .expect("claim rejection fixture");
        restarted
            .mark_in_flight(&rejected_id, "rejecting-worker")
            .await
            .expect("mark rejection fixture in flight");
        restarted
            .mark_rejected(&rejected_id, "rejecting-worker", "consumer declined")
            .await
            .expect("record rejection fixture");
        restarted
            .enqueue(&direct_delivery(&after_rejection_id, &rejection_session))
            .await
            .expect("enqueue operation after rejection");
        let automatic_after_rejection = restarted
            .claim_pending_batch(&rejection_session, "automatic-restart-drain", 30)
            .await
            .expect("run automatic drain after rejection");
        let rejection_snapshot = restarted
            .get(&rejected_id)
            .await
            .expect("read rejection fixture")
            .expect("rejection fixture exists");

        // Explicitly retrying a known rejection while a launcher is already
        // materializing must turn the same immutable row back into pending.
        // Leaving it rejected would make the request look queued while every
        // automatic drain correctly ignored it forever.
        let materializing_session = format!("rejected-resuming-{suffix}-{}", uuid::Uuid::new_v4());
        let materializing_id = format!(
            "rejected-resuming-operation-{suffix}-{}",
            uuid::Uuid::new_v4()
        );
        seed_session(pool, &materializing_session, "running").await;
        let materializing_delivery = direct_delivery(&materializing_id, &materializing_session);
        restarted
            .enqueue_claimed(&materializing_delivery, "materializing-first-owner", 30)
            .await
            .expect("reserve first materializing attempt");
        restarted
            .mark_in_flight(&materializing_id, "materializing-first-owner")
            .await
            .expect("start first materializing attempt");
        restarted
            .mark_rejected(
                &materializing_id,
                "materializing-first-owner",
                "consumer not ready",
            )
            .await
            .expect("reject first materializing attempt");
        let set_resuming_sql = portable(pool, "UPDATE sessions SET status = ? WHERE id = ?")
            .await
            .expect("prepare materializing status update");
        sqlx::query(&set_resuming_sql)
            .bind("resuming")
            .bind(&materializing_session)
            .execute(pool)
            .await
            .expect("mark retry session resuming");
        let materializing_retry = restarted
            .enqueue_claimed(&materializing_delivery, "materializing-retry-owner", 30)
            .await
            .expect("explicitly retry rejection during materialization");
        let materializing_batch = restarted
            .claim_pending_batch(&materializing_session, "materializer-owner", 30)
            .await
            .expect("materializer claims explicitly retried rejection");
        log.record(format!(
            "enqueued={:?} reserved_status={reserved_status} pre_send={pre_send:?} \
             recovered_pre_send={recovered_pre_send:?} retry={retry:?} \
             recovered_in_flight={recovered_in_flight:?} quarantined={quarantined:?} \
             reconciled_retry={reconciled_retry:?} rejection_retry={rejection_retry:?} \
             finalized={finalized:?} replay={replay:?} \
             reconciled_finalize={reconciled_finalize:?} fenced_batch={fenced_batch:?} \
             later_batch={later_batch:?} event_count={event_count} \
             automatic_after_rejection={automatic_after_rejection:?} \
             rejection_snapshot={rejection_snapshot:?} \
             materializing_retry={materializing_retry:?} \
             materializing_batch={materializing_batch:?}",
            enqueued.state
        ));

        assert_eq!(enqueued.state, SessionDeliveryState::Pending);
        assert_eq!(enqueued.enqueued_status.as_deref(), Some("paused"));
        assert_eq!(reserved_status, "resuming");
        assert!(matches!(pre_send, SessionDeliveryClaim::Send(_)));
        assert_eq!(recovered_pre_send, (1, 0));
        assert!(matches!(retry, SessionDeliveryClaim::Send(_)));
        assert_eq!(recovered_in_flight, (0, 1));
        assert!(matches!(quarantined, SessionDeliveryClaim::Uncertain(_)));
        assert!(matches!(reconciled_retry, SessionDeliveryClaim::Send(_)));
        assert!(matches!(rejection_retry, SessionDeliveryClaim::Send(_)));
        assert!(finalized.newly_finalized);
        assert!(!replay.newly_finalized);
        assert!(matches!(
            reconciled_finalize,
            SessionDeliveryClaim::Finalize(_)
        ));
        assert!(
            fenced_batch.is_empty(),
            "later input must remain fenced until DB finalization"
        );
        assert_eq!(later_batch.len(), 1);
        assert_eq!(later_batch[0].operation_id, later_id);
        assert_eq!(event_count, 1);
        assert_eq!(automatic_after_rejection.len(), 1);
        assert_eq!(
            automatic_after_rejection[0].operation_id,
            after_rejection_id
        );
        assert_eq!(rejection_snapshot.state, SessionDeliveryState::Rejected);
        assert_eq!(materializing_retry.state, SessionDeliveryState::Pending);
        assert_eq!(materializing_retry.attempt, 1);
        assert_eq!(materializing_batch.len(), 1);
        assert_eq!(materializing_batch[0].operation_id, materializing_id);
    }

    async fn exercise_atomic_live_claim_ordering(
        pool: &AnyPool,
        log: &mut FailureLog,
        suffix: &str,
    ) {
        let session_id = format!("live-claim-session-{suffix}-{}", uuid::Uuid::new_v4());
        let first_id = format!("live-claim-first-{suffix}-{}", uuid::Uuid::new_v4());
        let second_id = format!("live-claim-second-{suffix}-{}", uuid::Uuid::new_v4());
        seed_session(pool, &session_id, "running").await;
        let store = SessionDeliveryStore::new(pool);
        let first = store
            .enqueue_claimed(&direct_delivery(&first_id, &session_id), "live-owner-1", 30)
            .await
            .expect("atomically enqueue and claim first live operation");
        let second = store
            .enqueue_claimed(
                &direct_delivery(&second_id, &session_id),
                "live-owner-2",
                30,
            )
            .await
            .expect("atomically enqueue and claim second live operation");
        let recovery_batch = store
            .claim_pending_batch(&session_id, "registration-recovery", 30)
            .await
            .expect("attempt registration recovery across live claims");
        let second_before_first = store
            .mark_in_flight_if_ordered(&second_id, "live-owner-2", 30)
            .await
            .expect("test second ordered transition");
        let first_started = store
            .mark_in_flight_if_ordered(&first_id, "live-owner-1", 30)
            .await
            .expect("start first ordered operation");
        store
            .mark_acknowledged(&first_id, "live-owner-1")
            .await
            .expect("acknowledge first ordered operation");
        store.finalize(&first_id).await.expect("finalize first ordered operation");
        let second_started = store
            .mark_in_flight_if_ordered(&second_id, "live-owner-2", 30)
            .await
            .expect("start second ordered operation");
        store
            .mark_acknowledged(&second_id, "live-owner-2")
            .await
            .expect("acknowledge second ordered operation");
        store.finalize(&second_id).await.expect("finalize second ordered operation");

        // A registration drain is bounded by the sequence visible when the
        // subscriber became ready. A newer live request may acquire its own
        // claim before that drain transaction starts; that later claim must
        // not fence recovery of older pending work or both callers deadlock.
        let pending_before_registration =
            format!("registration-pending-{suffix}-{}", uuid::Uuid::new_v4());
        let second_pending_before_registration = format!(
            "registration-second-pending-{suffix}-{}",
            uuid::Uuid::new_v4()
        );
        let claimed_after_registration =
            format!("registration-live-{suffix}-{}", uuid::Uuid::new_v4());
        store
            .enqueue(&direct_delivery(&pending_before_registration, &session_id))
            .await
            .expect("enqueue pending operation visible at registration");
        store
            .enqueue(&direct_delivery(
                &second_pending_before_registration,
                &session_id,
            ))
            .await
            .expect("enqueue second pending operation visible at registration");
        let registration_watermark = store
            .delivery_sequence_watermark(&session_id)
            .await
            .expect("capture registration watermark");
        store
            .enqueue_claimed(
                &direct_delivery(&claimed_after_registration, &session_id),
                "post-registration-live-owner",
                30,
            )
            .await
            .expect("enqueue newer caller-owned operation");
        let bounded_recovery = store
            .claim_next_pending_through(
                &session_id,
                "registration-watermark-worker",
                30,
                registration_watermark,
            )
            .await
            .expect("claim pre-registration work across a newer live claim");
        let newer_after_recovery = store
            .get(&claimed_after_registration)
            .await
            .expect("read newer live operation")
            .expect("newer live operation exists");
        let second_pending_after_recovery = store
            .get(&second_pending_before_registration)
            .await
            .expect("read second pending operation")
            .expect("second pending operation exists");
        let final_rows = store
            .list_for_session(&session_id)
            .await
            .expect("read final ordered operations");
        log.record(format!(
            "live_claim_ordering first={first:?} second={second:?} \
             recovery_batch={recovery_batch:?} second_before_first={second_before_first} \
             first_started={first_started} second_started={second_started} \
             registration_watermark={registration_watermark} \
             bounded_recovery={bounded_recovery:?} \
             second_pending_after_recovery={second_pending_after_recovery:?} \
             newer_after_recovery={newer_after_recovery:?} \
             final_rows={final_rows:?}"
        ));

        assert_eq!(first.state, SessionDeliveryState::Claimed);
        assert_eq!(second.state, SessionDeliveryState::Claimed);
        assert!(
            recovery_batch.is_empty(),
            "recovery drain stole a live claim"
        );
        assert!(
            !second_before_first,
            "later live input started out of order"
        );
        assert!(first_started && second_started);
        let bounded_recovery = bounded_recovery
            .as_ref()
            .expect("older pending input should be claimed at the registration watermark");
        assert_eq!(
            bounded_recovery.operation_id, pending_before_registration,
            "a newer caller-owned claim must not fence older watermark work"
        );
        assert_eq!(
            second_pending_after_recovery.state,
            SessionDeliveryState::Pending,
            "one drain turn must not pre-lease its next sequential socket exchange"
        );
        assert_eq!(
            newer_after_recovery.state,
            SessionDeliveryState::Claimed,
            "the bounded recovery must not steal the newer live claim"
        );
        assert_eq!(
            final_rows[..2].iter().map(|row| row.state).collect::<Vec<_>>(),
            vec![
                SessionDeliveryState::Delivered,
                SessionDeliveryState::Delivered
            ]
        );
    }

    async fn exercise_atomic_source_finalization(
        pool: &AnyPool,
        log: &mut FailureLog,
        suffix: &str,
    ) {
        let tenant = TenantContext::default();
        let org_id = tenant.org_id().as_str().to_string();
        let task_id = format!("delivery-source-task-{suffix}-{}", uuid::Uuid::new_v4());
        TaskStore::new(pool, &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "source finalization fixture".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create source finalization task");

        let suggestion_session = format!(
            "suggestion-source-session-{suffix}-{}",
            uuid::Uuid::new_v4()
        );
        let feedback_session = format!("feedback-source-session-{suffix}-{}", uuid::Uuid::new_v4());
        seed_session(pool, &suggestion_session, "running").await;
        seed_session(pool, &feedback_session, "running").await;

        let suggestion_id = format!("suggestion-source-{suffix}-{}", uuid::Uuid::new_v4());
        SessionSuggestionStore::new(pool)
            .create(&NewSessionSuggestion {
                id: suggestion_id.clone(),
                session_id: suggestion_session.clone(),
                org_id: org_id.clone(),
                grant_id: None,
                suggester_id: "reviewer".to_string(),
                suggester_kind: "collaborator".to_string(),
                suggester_display: "Reviewer".to_string(),
                suggester_trust: "trusted".to_string(),
                category: None,
                body: "original proposal".to_string(),
                hold_reason: Some("manual approval".to_string()),
                correlated_notification_id: None,
                created_at: 1,
            })
            .await
            .expect("create suggestion source");
        let feedback = FeedbackRequestStore::new(pool, &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Proceed?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(feedback_session.clone()),
                content_dir: None,
                timeout: None,
                expires_at: Some("1970-01-01T00:00:00.000Z".to_string()),
                origin: None,
            })
            .await
            .expect("create feedback source");

        let suggestion_operation = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &suggestion_session,
            "suggestion",
            &suggestion_id,
        );
        let feedback_operation = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &feedback_session,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let sources = [
            NewSessionDelivery {
                operation_id: suggestion_operation.clone(),
                session_id: suggestion_session.clone(),
                org_id: org_id.clone(),
                message: "approved proposal".to_string(),
                idempotency_key: "suggestion:approved proposal".to_string(),
                events: vec![SessionDeliveryEvent {
                    kind: "log".to_string(),
                    payload: "{}".to_string(),
                }],
                completion: SessionDeliveryCompletion::Suggestion {
                    suggestion_id: suggestion_id.clone(),
                    decided_by: "owner".to_string(),
                    edited_body: Some("approved proposal".to_string()),
                    decided_at: 2,
                    audit_events: approval_audits("owner", "reviewer"),
                },
            },
            NewSessionDelivery {
                operation_id: feedback_operation.clone(),
                session_id: feedback_session,
                org_id: org_id.clone(),
                message: "yes".to_string(),
                idempotency_key: "feedback:yes".to_string(),
                events: vec![SessionDeliveryEvent {
                    kind: "log".to_string(),
                    payload: "{}".to_string(),
                }],
                completion: SessionDeliveryCompletion::Feedback {
                    feedback_id: feedback.id.0,
                    response_json: "\"yes\"".to_string(),
                    response_comment: None,
                    responder_user_id: None,
                },
            },
        ];
        let store = SessionDeliveryStore::new(pool);
        let mut missing_audit = sources[0].clone();
        missing_audit.operation_id = format!("missing-audit-{}", uuid::Uuid::new_v4());
        if let SessionDeliveryCompletion::Suggestion { audit_events, .. } =
            &mut missing_audit.completion
        {
            audit_events.clear();
        }
        let missing_audit_result = store.enqueue(&missing_audit).await;

        let mut reordered_audit = sources[0].clone();
        reordered_audit.operation_id = format!("reordered-audit-{}", uuid::Uuid::new_v4());
        if let SessionDeliveryCompletion::Suggestion { audit_events, .. } =
            &mut reordered_audit.completion
        {
            audit_events.insert(
                0,
                SessionDeliveryAuditEvent {
                    action: "suggest:auto_approve".to_string(),
                    details: serde_json::json!({
                        "actor": "owner",
                        "approver": "owner",
                        "originator": "reviewer",
                        "auto": true,
                    }),
                },
            );
        }
        let reordered_audit_result = store.enqueue(&reordered_audit).await;

        let mut oversized_audit = sources[0].clone();
        oversized_audit.operation_id = format!("oversized-audit-{}", uuid::Uuid::new_v4());
        if let SessionDeliveryCompletion::Suggestion { audit_events, .. } =
            &mut oversized_audit.completion
        {
            audit_events[0].details["padding"] = serde_json::Value::String("x".repeat(16_384));
        }
        let oversized_audit_result = store.enqueue(&oversized_audit).await;

        assert!(matches!(
            missing_audit_result,
            Err(SessionDeliveryStoreError::Invalid(_))
        ));
        assert!(matches!(
            reordered_audit_result,
            Err(SessionDeliveryStoreError::Invalid(_))
        ));
        assert!(matches!(
            oversized_audit_result,
            Err(SessionDeliveryStoreError::Invalid(_))
        ));
        let mut suggestion_retry = None;
        let mut conflicting_retry = None;
        let mut conflicting_audit_retry = None;
        let mut reserved_feedback_withdrawal = None;
        let mut reserved_feedback_expirations = None;
        let mut reserved_feedback_update = None;
        let mut reserved_feedback_delete = None;
        for source in &sources {
            store.enqueue(source).await.expect("reserve source operation");
            if matches!(
                &source.completion,
                SessionDeliveryCompletion::Feedback { .. }
            ) {
                let feedback_store = FeedbackRequestStore::new(pool, &tenant);
                reserved_feedback_withdrawal = Some(feedback_store.withdraw(feedback.id).await);
                reserved_feedback_expirations =
                    Some(feedback_store.expire_overdue().await.expect("run expiry sweep"));
                reserved_feedback_update = Some(
                    feedback_store
                        .update(
                            feedback.id,
                            &crate::UpdateFeedbackRequestParams {
                                status: Some(crate::FeedbackStatus::Answered),
                                response: Some(serde_json::json!("competing answer")),
                                ..Default::default()
                            },
                        )
                        .await,
                );
                reserved_feedback_delete = Some(feedback_store.delete(feedback.id).await);
                let reserved = feedback_store
                    .get(feedback.id)
                    .await
                    .expect("read reserved feedback")
                    .expect("reserved feedback exists");
                assert_eq!(reserved.status, crate::FeedbackStatus::Pending);
                assert_eq!(
                    reserved.delivery_operation_id.as_deref(),
                    Some(source.operation_id.as_str())
                );
            }
            assert!(matches!(
                store.claim(&source.operation_id, "source-worker", 30).await,
                Ok(SessionDeliveryClaim::Send(_))
            ));
            store
                .mark_in_flight(&source.operation_id, "source-worker")
                .await
                .expect("mark source operation in flight");
            if matches!(
                &source.completion,
                SessionDeliveryCompletion::Suggestion { .. }
            ) {
                store
                    .mark_rejected(
                        &source.operation_id,
                        "source-worker",
                        "consumer explicitly rejected before apply",
                    )
                    .await
                    .expect("record source rejection");
                let mut retry = source.clone();
                if let SessionDeliveryCompletion::Suggestion { decided_at, .. } =
                    &mut retry.completion
                {
                    *decided_at = 999;
                }
                suggestion_retry = Some(
                    store.enqueue(&retry).await.expect("rearm explicitly rejected suggestion"),
                );

                let mut conflicting = retry.clone();
                if let SessionDeliveryCompletion::Suggestion { edited_body, .. } =
                    &mut conflicting.completion
                {
                    *edited_body = Some("different approval".to_string());
                }
                conflicting_retry = Some(store.enqueue(&conflicting).await);
                let mut conflicting_audit = retry.clone();
                if let SessionDeliveryCompletion::Suggestion { audit_events, .. } =
                    &mut conflicting_audit.completion
                {
                    audit_events[0].details["edited"] = serde_json::Value::Bool(true);
                }
                conflicting_audit_retry = Some(store.enqueue(&conflicting_audit).await);
                assert!(matches!(
                    store.claim(&source.operation_id, "source-worker-retry", 30).await,
                    Ok(SessionDeliveryClaim::Send(_))
                ));
                store
                    .mark_in_flight(&source.operation_id, "source-worker-retry")
                    .await
                    .expect("mark suggestion retry in flight");
                store
                    .mark_acknowledged(&source.operation_id, "source-worker-retry")
                    .await
                    .expect("acknowledge suggestion retry");
            } else {
                store
                    .mark_acknowledged(&source.operation_id, "source-worker")
                    .await
                    .expect("acknowledge source operation");
            }
            store.finalize(&source.operation_id).await.expect("finalize source operation");
        }
        let suggestion_finalize_replay = store
            .finalize(&suggestion_operation)
            .await
            .expect("replay finalized suggestion operation");

        let approval_audit_sql = portable(
            pool,
            "SELECT path, operation, CAST(details AS TEXT) FROM audit_events \
             WHERE CAST(org_id AS TEXT) = ? AND session_id = ? \
              AND path = ? ORDER BY id",
        )
        .await
        .expect("prepare approval audit verification query");
        let approval_audits: Vec<(String, String, String)> = sqlx::query_as(&approval_audit_sql)
            .bind(&org_id)
            .bind(&suggestion_session)
            .bind(format!("suggest:approve:{suggestion_id}"))
            .fetch_all(pool)
            .await
            .expect("read atomically finalized approval audit");

        let suggestion = SessionSuggestionStore::new(pool)
            .get(&suggestion_id, &org_id)
            .await
            .expect("read finalized suggestion")
            .expect("suggestion exists");
        let feedback = FeedbackRequestStore::new(pool, &tenant)
            .get(feedback.id)
            .await
            .expect("read finalized feedback")
            .expect("feedback exists");
        log.record(format!(
            "source_finalization suggestion_status={} suggestion_operation={:?} \
             feedback_status={} feedback_operation={:?} suggestion_retry={suggestion_retry:?} \
             conflicting_retry={conflicting_retry:?} \
             conflicting_audit_retry={conflicting_audit_retry:?} \
             missing_audit_result={missing_audit_result:?} \
             reordered_audit_result={reordered_audit_result:?} \
             oversized_audit_result={oversized_audit_result:?} \
             reserved_feedback_withdrawal={reserved_feedback_withdrawal:?} \
             reserved_feedback_expirations={reserved_feedback_expirations:?} \
             reserved_feedback_update={reserved_feedback_update:?} \
             reserved_feedback_delete={reserved_feedback_delete:?} \
             suggestion_finalize_replay={suggestion_finalize_replay:?} \
             approval_audits={approval_audits:?}",
            suggestion.status,
            suggestion.delivery_operation_id,
            feedback.status,
            feedback.delivery_operation_id
        ));

        assert_eq!(suggestion.status, "approved");
        assert!(!suggestion_finalize_replay.newly_finalized);
        assert_eq!(
            approval_audits.len(),
            1,
            "approval audit must commit exactly once with durable finalization"
        );
        assert_eq!(approval_audits[0].1, "suggest:approve");
        let approval_details: serde_json::Value =
            serde_json::from_str(&approval_audits[0].2).expect("decode approval audit details");
        assert_eq!(approval_details["actor"], "owner");
        assert_eq!(approval_details["originator"], "reviewer");
        assert_eq!(
            suggestion_retry.as_ref().map(|operation| operation.state),
            Some(SessionDeliveryState::Pending),
            "an explicit exact retry must re-arm a known-not-delivered rejection before it can be claimed again"
        );
        assert!(matches!(
            conflicting_retry,
            Some(Err(SessionDeliveryStoreError::Invalid(_)))
        ));
        assert!(matches!(
            conflicting_audit_retry,
            Some(Err(SessionDeliveryStoreError::Invalid(_)))
        ));
        assert!(reserved_feedback_withdrawal.is_some_and(|result| result.is_err()));
        assert_eq!(reserved_feedback_expirations, Some(0));
        assert!(reserved_feedback_update.is_some_and(|result| result.is_err()));
        assert!(reserved_feedback_delete.is_some_and(|result| result.is_err()));
        assert_eq!(
            suggestion.delivery_operation_id.as_deref(),
            Some(suggestion_operation.as_str())
        );
        assert_eq!(suggestion.decided_by.as_deref(), Some("owner"));
        assert_eq!(suggestion.edited_body.as_deref(), Some("approved proposal"));
        assert_eq!(feedback.status.to_string(), "answered");
        assert_eq!(
            feedback.delivery_operation_id.as_deref(),
            Some(feedback_operation.as_str())
        );
        assert_eq!(
            feedback.response,
            Some(serde_json::Value::String("yes".to_string()))
        );
    }

    /// Exercise the API-facing source projections separately from a worker
    /// drain. After a restart, reads may be the only activity for a while; they
    /// must expose expired post-send leases as quarantined rather than leaving
    /// the transient `in_flight` state visible indefinitely.
    async fn exercise_source_projection_recovers_expired_lease(
        pool: &AnyPool,
        log: &mut FailureLog,
        suffix: &str,
    ) {
        let tenant = TenantContext::default();
        let org_id = tenant.org_id().as_str().to_string();
        let task_id = format!("projection-task-{suffix}-{}", uuid::Uuid::new_v4());
        TaskStore::new(pool, &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "delivery projection fixture".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create projection task");

        let suggestion_session = format!(
            "projection-suggestion-session-{suffix}-{}",
            uuid::Uuid::new_v4()
        );
        seed_session(pool, &suggestion_session, "running").await;
        let suggestion_id = format!("projection-suggestion-{suffix}-{}", uuid::Uuid::new_v4());
        SessionSuggestionStore::new(pool)
            .create(&NewSessionSuggestion {
                id: suggestion_id.clone(),
                session_id: suggestion_session.clone(),
                org_id: org_id.clone(),
                grant_id: None,
                suggester_id: "reviewer".to_string(),
                suggester_kind: "collaborator".to_string(),
                suggester_display: "Reviewer".to_string(),
                suggester_trust: "trusted".to_string(),
                category: None,
                body: "projection proposal".to_string(),
                hold_reason: Some("manual approval".to_string()),
                correlated_notification_id: None,
                created_at: 1,
            })
            .await
            .expect("create projection suggestion");
        let suggestion_operation = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &suggestion_session,
            "suggestion",
            &suggestion_id,
        );
        let suggestion_delivery = NewSessionDelivery {
            operation_id: suggestion_operation.clone(),
            session_id: suggestion_session,
            org_id: org_id.clone(),
            message: "projection proposal".to_string(),
            idempotency_key: "suggestion:projection proposal".to_string(),
            events: vec![],
            completion: SessionDeliveryCompletion::Suggestion {
                suggestion_id: suggestion_id.clone(),
                decided_by: "owner".to_string(),
                edited_body: None,
                decided_at: 2,
                audit_events: approval_audits("owner", "reviewer"),
            },
        };
        let store = SessionDeliveryStore::new(pool);
        store
            .enqueue(&suggestion_delivery)
            .await
            .expect("enqueue projection suggestion");
        let suggestion_claim = store
            .claim(&suggestion_operation, "projection-suggestion-worker", 30)
            .await
            .expect("claim projection suggestion");
        store
            .mark_in_flight(&suggestion_operation, "projection-suggestion-worker")
            .await
            .expect("mark projection suggestion in flight");
        expire_claim(pool, &suggestion_operation).await;
        let suggestion_before = store
            .get(&suggestion_operation)
            .await
            .expect("read suggestion operation before projection recovery")
            .expect("suggestion operation exists");
        let suggestion_projection = SessionSuggestionStore::new(pool)
            .get(&suggestion_id, &org_id)
            .await
            .expect("project suggestion after expired lease")
            .expect("suggestion projection exists");
        let suggestion_after = store
            .get(&suggestion_operation)
            .await
            .expect("read suggestion operation after projection recovery")
            .expect("suggestion operation remains present");

        let feedback_session = format!(
            "projection-feedback-session-{suffix}-{}",
            uuid::Uuid::new_v4()
        );
        seed_session(pool, &feedback_session, "running").await;
        let feedback = FeedbackRequestStore::new(pool, &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: task_id.clone(),
                feedback_type: FeedbackType::Question,
                question: "Project this delivery state?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(feedback_session.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create projection feedback request");
        let feedback_operation = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &feedback_session,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let feedback_delivery = NewSessionDelivery {
            operation_id: feedback_operation.clone(),
            session_id: feedback_session,
            org_id,
            message: "yes".to_string(),
            idempotency_key: "feedback:yes".to_string(),
            events: vec![],
            completion: SessionDeliveryCompletion::Feedback {
                feedback_id: feedback.id.0,
                response_json: "\"yes\"".to_string(),
                response_comment: None,
                responder_user_id: None,
            },
        };
        store.enqueue(&feedback_delivery).await.expect("enqueue projection feedback");
        let feedback_claim = store
            .claim(&feedback_operation, "projection-feedback-worker", 30)
            .await
            .expect("claim projection feedback");
        store
            .mark_in_flight(&feedback_operation, "projection-feedback-worker")
            .await
            .expect("mark projection feedback in flight");
        expire_claim(pool, &feedback_operation).await;
        let feedback_before = store
            .get(&feedback_operation)
            .await
            .expect("read feedback operation before projection recovery")
            .expect("feedback operation exists");
        let feedback_projection = FeedbackRequestStore::new(pool, &tenant)
            .get(feedback.id)
            .await
            .expect("project feedback after expired lease")
            .expect("feedback projection exists");
        let feedback_after = store
            .get(&feedback_operation)
            .await
            .expect("read feedback operation after projection recovery")
            .expect("feedback operation remains present");

        log.record(format!(
            "projection_recovery suggestion_claim={suggestion_claim:?} \
             suggestion_before={:?} suggestion_projected={:?} suggestion_after={:?} \
             feedback_claim={feedback_claim:?} feedback_before={:?} \
             feedback_projected={:?} feedback_after={:?}",
            suggestion_before.state,
            suggestion_projection.delivery_operation_state,
            suggestion_after.state,
            feedback_before.state,
            feedback_projection.delivery_operation_state,
            feedback_after.state,
        ));

        assert!(matches!(suggestion_claim, SessionDeliveryClaim::Send(_)));
        assert_eq!(suggestion_before.state, SessionDeliveryState::InFlight);
        assert_eq!(
            suggestion_projection.delivery_operation_state.as_deref(),
            Some("uncertain")
        );
        assert_eq!(suggestion_after.state, SessionDeliveryState::Uncertain);
        assert!(matches!(feedback_claim, SessionDeliveryClaim::Send(_)));
        assert_eq!(feedback_before.state, SessionDeliveryState::InFlight);
        assert_eq!(
            feedback_projection.delivery_operation_state.as_deref(),
            Some("uncertain")
        );
        assert_eq!(feedback_after.state, SessionDeliveryState::Uncertain);
    }

    async fn exercise_sqlite_approval_audit_failure_is_atomic(
        pool: &AnyPool,
        log: &mut FailureLog,
    ) {
        let org_id = TenantContext::default().org_id().as_str().to_string();
        let session_id = format!("audit-failure-session-{}", uuid::Uuid::new_v4());
        let suggestion_id = format!("audit-failure-suggestion-{}", uuid::Uuid::new_v4());
        seed_session(pool, &session_id, "running").await;
        SessionSuggestionStore::new(pool)
            .create(&NewSessionSuggestion {
                id: suggestion_id.clone(),
                session_id: session_id.clone(),
                org_id: org_id.clone(),
                grant_id: None,
                suggester_id: "reviewer".to_string(),
                suggester_kind: "collaborator".to_string(),
                suggester_display: "Reviewer".to_string(),
                suggester_trust: "trusted".to_string(),
                category: None,
                body: "audit this approval".to_string(),
                hold_reason: Some("manual approval".to_string()),
                correlated_notification_id: None,
                created_at: 1,
            })
            .await
            .expect("create atomic audit failure suggestion");
        let operation_id = stable_session_delivery_operation_id(
            &org_id,
            &session_id,
            "suggestion",
            &suggestion_id,
        );
        let delivery = NewSessionDelivery {
            operation_id: operation_id.clone(),
            session_id: session_id.clone(),
            org_id: org_id.clone(),
            message: "audit this approval".to_string(),
            idempotency_key: "suggestion:audit-failure".to_string(),
            events: vec![SessionDeliveryEvent {
                kind: "log".to_string(),
                payload: "{}".to_string(),
            }],
            completion: SessionDeliveryCompletion::Suggestion {
                suggestion_id: suggestion_id.clone(),
                decided_by: "owner".to_string(),
                edited_body: None,
                decided_at: 2,
                audit_events: approval_audits("owner", "reviewer"),
            },
        };
        let store = SessionDeliveryStore::new(pool);
        store.enqueue(&delivery).await.expect("enqueue approval with audit");
        assert!(matches!(
            store.claim(&operation_id, "audit-worker", 30).await,
            Ok(SessionDeliveryClaim::Send(_))
        ));
        store
            .mark_in_flight(&operation_id, "audit-worker")
            .await
            .expect("mark approval in flight");
        store
            .mark_acknowledged(&operation_id, "audit-worker")
            .await
            .expect("acknowledge approval transport");

        sqlx::query(
            "CREATE TRIGGER fail_durable_approval_audit \
             BEFORE INSERT ON audit_events \
             WHEN NEW.operation = 'suggest:approve' \
             BEGIN SELECT RAISE(ABORT, 'injected approval audit failure'); END",
        )
        .execute(pool)
        .await
        .expect("install approval audit failure trigger");
        let failed_finalize = store.finalize(&operation_id).await;
        let operation_after_failure = store
            .get(&operation_id)
            .await
            .expect("read operation after injected audit failure")
            .expect("operation remains after injected audit failure");
        let suggestion_after_failure = SessionSuggestionStore::new(pool)
            .get(&suggestion_id, &org_id)
            .await
            .expect("read suggestion after injected audit failure")
            .expect("suggestion remains after injected audit failure");
        let history_after_failure: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM session_events WHERE delivery_operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(pool)
        .await
        .expect("count history after injected audit failure");
        let audit_path = format!("suggest:approve:{suggestion_id}");
        let audits_after_failure: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE path = ?")
                .bind(&audit_path)
                .fetch_one(pool)
                .await
                .expect("count audits after injected audit failure");

        assert!(matches!(
            failed_finalize,
            Err(SessionDeliveryStoreError::Db(_))
        ));
        assert_eq!(
            operation_after_failure.state,
            SessionDeliveryState::Acknowledged
        );
        assert_eq!(suggestion_after_failure.status, "pending");
        assert_eq!(history_after_failure, 0);
        assert_eq!(audits_after_failure, 0);

        sqlx::query("DROP TRIGGER fail_durable_approval_audit")
            .execute(pool)
            .await
            .expect("remove approval audit failure trigger");
        let recovered = store.finalize(&operation_id).await.expect("retry atomic finalization");
        let replay = store.finalize(&operation_id).await.expect("replay atomic finalization");
        let final_audits: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE path = ?")
                .bind(&audit_path)
                .fetch_one(pool)
                .await
                .expect("count recovered approval audits");
        let final_history: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM session_events WHERE delivery_operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(pool)
        .await
        .expect("count recovered approval history");
        log.record(format!(
            "failed_finalize={failed_finalize:?}\noperation_after_failure={operation_after_failure:?}\n\
             suggestion_after_failure={suggestion_after_failure:?}\n\
             history_after_failure={history_after_failure}\naudits_after_failure={audits_after_failure}\n\
             recovered={recovered:?}\nreplay={replay:?}\n\
             final_audits={final_audits}\nfinal_history={final_history}"
        ));
        assert!(recovered.newly_finalized);
        assert!(!replay.newly_finalized);
        assert_eq!(recovered.operation.state, SessionDeliveryState::Delivered);
        assert_eq!(final_audits, 1);
        assert_eq!(final_history, delivery.events.len() as i64);
    }

    #[tokio::test]
    async fn sqlite_source_finalization() {
        let mut log = FailureLog::new("sqlite-source-finalization");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        exercise_atomic_source_finalization(db.pool(), &mut log, "sqlite-focused").await;
        exercise_sqlite_approval_audit_failure_is_atomic(db.pool(), &mut log).await;
    }

    #[tokio::test]
    async fn sqlite_claim_crash_recovery_quarantines_ambiguity_and_finalizes_once() {
        let mut log = FailureLog::new("sqlite-crash-recovery");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        exercise_crash_recovery(db.pool(), &mut log, "sqlite").await;
        exercise_atomic_live_claim_ordering(db.pool(), &mut log, "sqlite").await;
        exercise_atomic_source_finalization(db.pool(), &mut log, "sqlite").await;
        exercise_source_projection_recovers_expired_lease(db.pool(), &mut log, "sqlite").await;
    }

    #[tokio::test]
    async fn postgres_claim_crash_recovery_quarantines_ambiguity_and_finalizes_once() {
        let mut log = FailureLog::new("postgres-crash-recovery");
        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide ephemeral PostgreSQL");
        log.record(format!("database_url_scheme={:?}", url.split(':').next()));
        assert!(url.starts_with("postgres://") || url.starts_with("postgresql://"));
        let db = Database::open_postgres(&url, &crate::PostgresConfig::default())
            .await
            .expect("open migrated PostgreSQL database");
        exercise_crash_recovery(db.pool(), &mut log, "postgres").await;
        exercise_atomic_live_claim_ordering(db.pool(), &mut log, "postgres").await;
        exercise_atomic_source_finalization(db.pool(), &mut log, "postgres").await;
        exercise_source_projection_recovers_expired_lease(db.pool(), &mut log, "postgres").await;
    }

    #[tokio::test]
    async fn enqueue_rejects_missing_or_cross_org_session() {
        let mut log = FailureLog::new("enqueue-session-ownership");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        let store = SessionDeliveryStore::new(db.pool());
        let missing_id = format!("missing-session-{}", uuid::Uuid::new_v4());
        let missing_operation = format!("missing-operation-{}", uuid::Uuid::new_v4());
        let missing = store.enqueue(&direct_delivery(&missing_operation, &missing_id)).await;

        let session_id = format!("owned-session-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let mut cross_org = direct_delivery(
            &format!("cross-org-operation-{}", uuid::Uuid::new_v4()),
            &session_id,
        );
        cross_org.org_id = uuid::Uuid::new_v4().to_string();
        let wrong_org = store.enqueue(&cross_org).await;
        let raw_cross_org = sqlx::query(
            "INSERT INTO session_delivery_operations (operation_id, session_id, org_id, \
             delivery_sequence, source_kind, message, idempotency_key, events_json, completion_json, state, \
             created_at, updated_at) VALUES (?, ?, ?, 1, 'direct', 'raw prompt', 'direct:raw prompt', '[]', \
             '{\"kind\":\"direct\"}', 'pending', '0', '0')",
        )
        .bind(format!("raw-cross-org-operation-{}", uuid::Uuid::new_v4()))
        .bind(&session_id)
        .bind(&cross_org.org_id)
        .execute(db.pool())
        .await;
        let row_count: i64 = sqlx::query(
            "SELECT COUNT(*) AS count FROM session_delivery_operations WHERE session_id = ?",
        )
        .bind(&session_id)
        .fetch_one(db.pool())
        .await
        .expect("count rejected operations")
        .try_get("count")
        .expect("decode operation count");
        log.record(format!(
            "missing={missing:?} wrong_org={wrong_org:?} raw_cross_org={raw_cross_org:?} \
             row_count={row_count}"
        ));

        assert!(matches!(
            missing,
            Err(SessionDeliveryStoreError::Invalid(_))
        ));
        assert!(matches!(
            wrong_org,
            Err(SessionDeliveryStoreError::Invalid(_))
        ));
        assert!(
            raw_cross_org.is_err(),
            "the database must reject cross-org confused-deputy rows even outside the store API"
        );
        assert_eq!(
            row_count, 0,
            "rejected ownership checks must not append inbox rows"
        );
    }

    #[tokio::test]
    async fn stable_operation_retry_rejects_changed_history_events() {
        let mut log = FailureLog::new("stable-operation-event-replay");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        let session_id = format!("event-conflict-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("event-conflict-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        let original = direct_delivery(&operation_id, &session_id);
        store.enqueue(&original).await.expect("enqueue original operation");
        let mut changed = original.clone();
        changed.events[0].payload = r#"{"message":"changed attribution"}"#.to_string();
        let retry = store.enqueue(&changed).await;
        let persisted = store
            .get(&operation_id)
            .await
            .expect("load original operation")
            .expect("operation exists");
        log.record(format!(
            "retry={retry:?} persisted_events={:?}",
            persisted.events
        ));

        assert!(matches!(retry, Err(SessionDeliveryStoreError::Invalid(_))));
        assert_eq!(persisted.events, original.events);
    }

    #[tokio::test]
    async fn stable_operation_retry_rejects_changed_full_payload_identity() {
        let mut log = FailureLog::new("stable-operation-full-payload-replay");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        let session_id = format!("payload-conflict-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("payload-conflict-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        let original = direct_delivery(&operation_id, &session_id);
        store.enqueue(&original).await.expect("enqueue original operation");
        let mut changed = original.clone();
        changed.idempotency_key = "direct:changed-attribution".to_string();
        let retry = store.enqueue(&changed).await;
        let persisted = store
            .get(&operation_id)
            .await
            .expect("load original operation")
            .expect("operation exists");
        log.record(format!(
            "retry={retry:?} persisted_key={:?}",
            persisted.idempotency_key
        ));

        assert!(matches!(retry, Err(SessionDeliveryStoreError::Invalid(_))));
        assert_eq!(persisted.idempotency_key, original.idempotency_key);
    }

    #[tokio::test]
    async fn finalization_rejects_conflicting_persisted_event_index() {
        let mut log = FailureLog::new("finalization-event-index-conflict");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        let session_id = format!("finalize-conflict-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("finalize-conflict-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        let delivery = direct_delivery(&operation_id, &session_id);
        store.enqueue(&delivery).await.expect("enqueue operation");
        assert!(matches!(
            store.claim(&operation_id, "finalize-worker", 30).await,
            Ok(SessionDeliveryClaim::Send(_))
        ));
        store
            .mark_in_flight(&operation_id, "finalize-worker")
            .await
            .expect("mark operation in flight");
        store
            .mark_acknowledged(&operation_id, "finalize-worker")
            .await
            .expect("acknowledge operation");
        sqlx::query(
            "INSERT INTO session_events \
             (session_id, seq, kind, payload, created_at, delivery_operation_id, \
              delivery_event_index) VALUES (?, 1, 'log', ?, '0', ?, 0)",
        )
        .bind(&session_id)
        .bind(r#"{"message":"conflicting durable history"}"#)
        .bind(&operation_id)
        .execute(db.pool())
        .await
        .expect("inject conflicting event index");

        let result = store.finalize(&operation_id).await;
        let operation = store
            .get(&operation_id)
            .await
            .expect("read operation after conflict")
            .expect("operation remains present");
        log.record(format!("result={result:?} operation={operation:?}"));

        assert!(matches!(result, Err(SessionDeliveryStoreError::Invalid(_))));
        assert_eq!(operation.state, SessionDeliveryState::Acknowledged);
    }

    #[tokio::test]
    async fn expired_live_request_claim_is_rejected_and_never_recovered_by_registration() {
        let mut log = FailureLog::new("expired-live-request-claim");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        let session_id = format!("abandoned-request-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("abandoned-request-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        let enqueued = store
            .enqueue_claimed(
                &direct_delivery(&operation_id, &session_id),
                "rest-delivery-abandoned-request",
                30,
            )
            .await
            .expect("enqueue caller-owned operation");
        expire_claim(db.pool(), &operation_id).await;
        let recovery = store.recover_stale_claims().await.expect("recover expired claim");
        let operation = store
            .get(&operation_id)
            .await
            .expect("read recovered operation")
            .expect("operation exists");
        let registration_batch = store
            .claim_pending_batch(&session_id, "registered-materializer", 30)
            .await
            .expect("run registration recovery");
        log.record(format!(
            "enqueued={enqueued:?} recovery={recovery:?} operation={operation:?} \
             registration_batch={registration_batch:?}"
        ));

        assert_eq!(enqueued.state, SessionDeliveryState::Claimed);
        assert_eq!(recovery, (0, 0));
        assert_eq!(operation.state, SessionDeliveryState::Rejected);
        assert_eq!(
            operation.last_error.as_deref(),
            Some("live request ended before transport")
        );
        assert!(
            registration_batch.is_empty(),
            "registration must not deliver an abandoned HTTP request"
        );
    }

    #[tokio::test]
    async fn contended_enqueue_starts_claim_lease_after_session_lock() {
        let mut log = FailureLog::new("contended-enqueue-claim-lease");
        let dir = tempfile::tempdir().expect("create claim-lease database directory");
        let path = dir.path().join("claim-lease.sqlite");
        let url = format!("sqlite:{}?mode=rwc", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open file-backed claim-lease database");
        let session_id = format!("claim-lease-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("claim-lease-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;

        let mut blocker = db.pool().acquire().await.expect("acquire blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("begin blocking write transaction");
        sqlx::query("UPDATE sessions SET status = status WHERE id = ?")
            .bind(&session_id)
            .execute(&mut *blocker)
            .await
            .expect("hold session write lock");

        let pool = db.pool().clone();
        let input = direct_delivery(&operation_id, &session_id);
        let enqueue = tokio::spawn(async move {
            SessionDeliveryStore::new(&pool)
                .enqueue_claimed(&input, "contended-owner", 1)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("release session write lock");

        let enqueued = enqueue
            .await
            .expect("contended enqueue task")
            .expect("enqueue after lock release");
        let store = SessionDeliveryStore::new(db.pool());
        let recovered =
            store.recover_stale_claims().await.expect("recover immediately after enqueue");
        let operation = store
            .get(&operation_id)
            .await
            .expect("read contended operation")
            .expect("contended operation exists");
        log.record(format!(
            "enqueued_state={:?} deadline={:?} recovered={recovered:?} final_state={:?}",
            enqueued.state, enqueued.claim_deadline, operation.state
        ));

        assert_eq!(enqueued.state, SessionDeliveryState::Claimed);
        assert_eq!(recovered, (0, 0));
        assert_eq!(
            operation.state,
            SessionDeliveryState::Claimed,
            "a claim must receive its full lease after the contended enqueue commits"
        );
    }

    #[tokio::test]
    async fn contended_renewal_starts_claim_lease_after_operation_lock() {
        let mut log = FailureLog::new("contended-renew-claim-lease");
        let dir = tempfile::tempdir().expect("create renewal database directory");
        let path = dir.path().join("renew-claim-lease.sqlite");
        let url = format!("sqlite:{}?mode=rwc", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open file-backed renewal database");
        let session_id = format!("renew-lease-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("renew-lease-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        store
            .enqueue_claimed(
                &direct_delivery(&operation_id, &session_id),
                "renewal-owner",
                30,
            )
            .await
            .expect("seed claimed renewal operation");

        let mut blocker = db.pool().acquire().await.expect("acquire blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("begin blocking renewal transaction");
        sqlx::query(
            "UPDATE session_delivery_operations SET operation_id = operation_id \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&mut *blocker)
        .await
        .expect("hold operation write lock");

        let pool = db.pool().clone();
        let renewal_operation_id = operation_id.clone();
        let renewal = tokio::spawn(async move {
            SessionDeliveryStore::new(&pool)
                .renew_claim(&renewal_operation_id, "renewal-owner", 1)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("release operation write lock");

        renewal
            .await
            .expect("contended renewal task")
            .expect("renew after lock release");
        let recovered =
            store.recover_stale_claims().await.expect("recover immediately after renewal");
        let operation = store
            .get(&operation_id)
            .await
            .expect("read renewed operation")
            .expect("renewed operation exists");
        log.record(format!(
            "deadline={:?} recovered={recovered:?} final_state={:?}",
            operation.claim_deadline, operation.state
        ));

        assert_eq!(recovered, (0, 0));
        assert_eq!(
            operation.state,
            SessionDeliveryState::Claimed,
            "a renewed claim must receive its full lease after lock contention"
        );
    }

    /// A finalization that reads the operation while another connection holds
    /// the write lock, and is still waiting when that writer commits, must
    /// finalize once the lock is free. On SQLite a deferred transaction that
    /// reads first holds a snapshot from before the commit, and its first
    /// write then fails at once with "database is locked" (`SQLITE_BUSY`, which
    /// `busy_timeout` cannot wait out:
    /// <https://www.sqlite.org/isolation.html>), so the finalization has to
    /// take the write lock before it reads. Measured in an end-to-end
    /// relaunch test: a resumed session's inbox drain finalized its wake while
    /// the resumed runtime's own session events were being written, failed
    /// this way, and stopped the runtime it had just started.
    #[tokio::test]
    async fn contended_finalization_waits_for_the_writer_and_finalizes() {
        let mut log = FailureLog::new("contended-finalization");
        let dir = tempfile::tempdir().expect("create finalization database directory");
        let path = dir.path().join("contended-finalization.sqlite");
        let url = format!("sqlite:{}?mode=rwc", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open file-backed finalization database");
        let session_id = format!("finalize-lock-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("finalize-lock-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        store
            .enqueue(&direct_delivery(&operation_id, &session_id))
            .await
            .expect("enqueue finalization fixture");
        assert!(matches!(
            store.claim(&operation_id, "finalize-worker", 30).await,
            Ok(SessionDeliveryClaim::Send(_))
        ));
        store
            .mark_in_flight(&operation_id, "finalize-worker")
            .await
            .expect("mark finalization fixture in flight");
        store
            .mark_acknowledged(&operation_id, "finalize-worker")
            .await
            .expect("acknowledge finalization fixture");

        // Another writer of the same session, as the resumed runtime's own
        // session events are, holds the write lock while the finalization starts.
        let mut blocker = db.pool().acquire().await.expect("acquire blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("begin blocking write transaction");
        sqlx::query("UPDATE sessions SET status = status WHERE id = ?")
            .bind(&session_id)
            .execute(&mut *blocker)
            .await
            .expect("hold the session write lock");

        let pool = db.pool().clone();
        let finalize_operation_id = operation_id.clone();
        let finalization = tokio::spawn(async move {
            SessionDeliveryStore::new(&pool).finalize(&finalize_operation_id).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("release the session write lock");

        let finalized = finalization.await.expect("contended finalization task");
        let state = store
            .get(&operation_id)
            .await
            .expect("read finalized operation")
            .expect("finalized operation exists")
            .state;
        log.record(format!(
            "finalized={:?} state={state:?}",
            finalized.as_ref().map(|f| f.newly_finalized)
        ));

        assert!(
            finalized.is_ok(),
            "a finalization that waited behind another writer must not fail: {finalized:?}"
        );
        assert_eq!(state, SessionDeliveryState::Delivered);
    }

    #[tokio::test]
    async fn reconciliation_audit_failure_rolls_back_state_decision() {
        let mut log = FailureLog::new("reconciliation-audit-rollback");
        let db = Database::open_in_memory().await.expect("open SQLite database");
        let session_id = format!("reconcile-audit-session-{}", uuid::Uuid::new_v4());
        let operation_id = format!("reconcile-audit-operation-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let store = SessionDeliveryStore::new(db.pool());
        store
            .enqueue(&direct_delivery(&operation_id, &session_id))
            .await
            .expect("enqueue reconciliation audit fixture");
        let claim = store.claim(&operation_id, "audit-worker", 30).await;
        if !matches!(claim, Ok(SessionDeliveryClaim::Send(_))) {
            log.record(format!("unexpected claim={claim:?}"));
            panic!("reconciliation audit fixture was not claimable");
        }
        store
            .mark_in_flight(&operation_id, "audit-worker")
            .await
            .expect("mark audit fixture in flight");
        expire_claim(db.pool(), &operation_id).await;
        store.recover_stale_claims().await.expect("quarantine audit fixture");
        sqlx::query("DROP TABLE audit_events")
            .execute(db.pool())
            .await
            .expect("inject audit persistence failure");

        let result = store
            .reconcile(
                &operation_id,
                &session_id,
                TenantContext::default().org_id().as_str(),
                true,
                "external evidence",
                "test-operator",
            )
            .await;
        let state = store
            .get(&operation_id)
            .await
            .expect("reload operation after rollback")
            .expect("operation remains present")
            .state;
        log.record(format!("result={result:?} state={state:?}"));

        assert!(matches!(result, Err(SessionDeliveryStoreError::Db(_))));
        assert_eq!(
            state,
            SessionDeliveryState::Uncertain,
            "an unaudited reconciliation decision must not commit"
        );
    }

    #[tokio::test]
    async fn acknowledged_operation_survives_injected_finalize_db_failure_without_resend() {
        let mut log = FailureLog::new("acknowledged-finalize-db-failure");
        let dir = tempfile::tempdir().expect("create SQLite database directory");
        let path = dir.path().join("delivery.sqlite");
        let url = format!("sqlite:{}?mode=rwc", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open file-backed SQLite database");
        let session_id = format!("db-failure-session-{}", uuid::Uuid::new_v4());
        seed_session(db.pool(), &session_id, "running").await;
        let tenant = TenantContext::default();
        let task_id = format!("db-failure-task-{}", uuid::Uuid::new_v4());
        TaskStore::new(db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "feedback DB-failure fixture".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create DB-failure feedback task");
        let feedback = FeedbackRequestStore::new(db.pool(), &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Proceed after restart?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create DB-failure feedback request");
        let operation_id = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &session_id,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let store = SessionDeliveryStore::new(db.pool());
        store
            .enqueue(&NewSessionDelivery {
                operation_id: operation_id.clone(),
                session_id: session_id.clone(),
                org_id: tenant.org_id().as_str().to_string(),
                message: "yes".to_string(),
                idempotency_key: "feedback:yes".to_string(),
                events: vec![SessionDeliveryEvent {
                    kind: "log".to_string(),
                    payload: "{}".to_string(),
                }],
                completion: SessionDeliveryCompletion::Feedback {
                    feedback_id: feedback.id.0,
                    response_json: "\"yes\"".to_string(),
                    response_comment: None,
                    responder_user_id: None,
                },
            })
            .await
            .expect("enqueue operation");
        assert!(matches!(
            store.claim(&operation_id, "worker", 30).await,
            Ok(SessionDeliveryClaim::Send(_))
        ));
        store.mark_in_flight(&operation_id, "worker").await.expect("mark in flight");
        store
            .mark_acknowledged(&operation_id, "worker")
            .await
            .expect("record transport acknowledgement");

        db.pool().close().await;
        let failed_finalize = store.finalize(&operation_id).await;
        drop(db);
        let reopened = Database::open(&url, &PoolConfig::default())
            .await
            .expect("reopen database after injected outage");
        let restarted = SessionDeliveryStore::new(reopened.pool());
        let before = restarted.get(&operation_id).await.expect("load acknowledged operation");
        let feedback_before = FeedbackRequestStore::new(reopened.pool(), &tenant)
            .get(feedback.id)
            .await
            .expect("load feedback before recovery finalization")
            .expect("feedback survives restart");
        let claim_after_restart = restarted
            .claim(&operation_id, "must-not-resend", 30)
            .await
            .expect("classify acknowledged operation after restart");
        let finalized = restarted.finalize(&operation_id).await.expect("finalize after recovery");
        let feedback_after = FeedbackRequestStore::new(reopened.pool(), &tenant)
            .get(feedback.id)
            .await
            .expect("load feedback after recovery finalization")
            .expect("feedback remains present");
        log.record(format!(
            "failed_finalize={failed_finalize:?} before={before:?} \
             feedback_before={} claim_after_restart={claim_after_restart:?} \
             finalized={finalized:?} feedback_after={} response_after={:?}",
            feedback_before.status, feedback_after.status, feedback_after.response,
        ));

        assert!(failed_finalize.is_err());
        assert_eq!(
            before.as_ref().map(|op| op.state),
            Some(SessionDeliveryState::Acknowledged)
        );
        assert!(matches!(
            claim_after_restart,
            SessionDeliveryClaim::Finalize(_)
        ));
        assert!(finalized.newly_finalized);
        assert_eq!(feedback_before.status.to_string(), "pending");
        assert_eq!(feedback_after.status.to_string(), "answered");
        assert_eq!(
            feedback_after.response,
            Some(serde_json::Value::String("yes".to_string()))
        );
    }
}
