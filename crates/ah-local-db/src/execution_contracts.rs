// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Admitted execution contracts (`specs/Execution-Profiles.md` § "Admission";
//! campaign milestone WA5; migrations `20261016000100_execution_contracts`
//! and `20261017000100_conversation_dispatch_and_binding_budgets`, which adds
//! the `conversation` caller and the caller-owned `binding`).
//!
//! Every launch path persists the contract it admitted **before** dispatch:
//! a task's own contract (written before the task row, so a launch that stops
//! between the two is recovered by its idempotency key under the contract it
//! was admitted with), and a child launch's (an SDK sub-session, an operation
//! session, a delegated agent's session) narrowed from its parent's. Rows are
//! immutable and never deleted: the database refuses UPDATE and DELETE
//! (triggers), and the hosted request role holds only SELECT and INSERT.
//!
//! `document` is the contract's RFC 8785 canonical JSON and `digest` its
//! content address; this module stores and returns them as text and leaves
//! verifying them to the reader (`ah_execution_profiles::admission::verify_stored`).
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]): on hosted
//! PostgreSQL the table is under forced row-level security keyed by `org_id`.

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// The caller kinds a contract may be recorded for.
pub const CALLER_KINDS: &[&str] = &[
    "manual",
    "schedule",
    "delegated-agent",
    "sub-session",
    "operation",
    "conversation",
    "manager",
];

/// One stored contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredContract {
    /// `ctr_…`.
    pub contract_id: String,
    /// The owning team, or `''` for the organization level.
    pub team_key: String,
    /// `sha256:` of `document`.
    pub digest: String,
    /// The RFC 8785 canonical JSON of the contract.
    pub document: String,
    /// The field origins, as JSON.
    pub origins: String,
    /// One of [`CALLER_KINDS`].
    pub caller_kind: String,
    /// The caller's own identity of the launch.
    pub caller_ref: Option<String>,
    /// The task the launch belongs to.
    pub task_id: Option<String>,
    /// The session a child launch was admitted for.
    pub session_id: Option<String>,
    /// The contract a child launch was narrowed from.
    pub parent_contract_id: Option<String>,
    /// The launch's idempotency key.
    pub idempotency_key: Option<String>,
    /// The digest of the request the key came with.
    pub request_digest: Option<String>,
    /// The admitting principal (a user id), when there was one.
    pub principal: Option<String>,
    /// The workspace whose configuration layer the profile resolved in.
    pub scope_workspace: Option<String>,
    /// When it was admitted.
    pub created_at: String,
    /// The binding that started the launch, inherited by its children.
    pub binding: Option<String>,
}

/// A contract to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewContract<'a> {
    /// `ctr_…`.
    pub contract_id: &'a str,
    /// The owning team, or `''`.
    pub team_key: &'a str,
    /// The content address of `document`.
    pub digest: &'a str,
    /// The canonical JSON.
    pub document: &'a str,
    /// The field origins, as JSON.
    pub origins: &'a str,
    /// One of [`CALLER_KINDS`].
    pub caller_kind: &'a str,
    /// The caller's own identity of the launch.
    pub caller_ref: Option<&'a str>,
    /// The task.
    pub task_id: Option<&'a str>,
    /// The session of a child launch.
    pub session_id: Option<&'a str>,
    /// The parent contract of a child launch.
    pub parent_contract_id: Option<&'a str>,
    /// The idempotency key.
    pub idempotency_key: Option<&'a str>,
    /// The digest of the request the key came with.
    pub request_digest: Option<&'a str>,
    /// The admitting principal.
    pub principal: Option<&'a str>,
    /// The configuration-scope workspace.
    pub scope_workspace: Option<&'a str>,
    /// The binding that started the launch.
    pub binding: Option<&'a str>,
}

/// Why a contract was not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractInsertOutcome {
    /// Stored.
    Inserted(StoredContract),
    /// A contract with the same idempotency key exists already; it is
    /// returned unchanged.
    IdempotencyKeyTaken(StoredContract),
    /// The task or session already has a contract; it is returned unchanged.
    SubjectTaken(StoredContract),
}

/// The session a task was started with, and the times the database recorded of
/// it ([`ExecutionContracts::first_session_of_task`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstTaskSession {
    /// The session.
    pub session_id: String,
    /// When the database first recorded the session: its first event, and its
    /// placement when it was placed on an executor. Each is the database's own
    /// clock at a moment the session already existed, and none is ever
    /// rewritten. Empty when neither was recorded.
    pub recorded_at: Vec<String>,
}

/// The admitted contracts of one organization.
pub struct ExecutionContracts;

const COLUMNS: &str = "contract_id, team_key, digest, document, origins, caller_kind, caller_ref, \
     task_id, session_id, parent_contract_id, idempotency_key, request_digest, principal, \
     scope_workspace, created_at, binding";

impl ExecutionContracts {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<StoredContract> {
        Ok(StoredContract {
            contract_id: row.try_get("contract_id")?,
            team_key: row.try_get("team_key")?,
            digest: row.try_get("digest")?,
            document: row.try_get("document")?,
            origins: row.try_get("origins")?,
            caller_kind: row.try_get("caller_kind")?,
            caller_ref: row.try_get("caller_ref")?,
            task_id: row.try_get("task_id")?,
            session_id: row.try_get("session_id")?,
            parent_contract_id: row.try_get("parent_contract_id")?,
            idempotency_key: row.try_get("idempotency_key")?,
            request_digest: row.try_get("request_digest")?,
            principal: row.try_get("principal")?,
            scope_workspace: row.try_get("scope_workspace")?,
            created_at: row.try_get("created_at")?,
            binding: row.try_get("binding")?,
        })
    }

    async fn one(
        conn: &mut sqlx::AnyConnection,
        where_clause: &str,
        org_id: &str,
        value: &str,
    ) -> crate::Result<Option<StoredContract>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM execution_contracts WHERE org_id = ? AND {where_clause}"
            ),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(value).fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Store a contract, unless its idempotency key, task or session already
    /// has one (that one is returned, unchanged).
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewContract<'_>,
    ) -> crate::Result<ContractInsertOutcome> {
        if !CALLER_KINDS.contains(&new.caller_kind) {
            return Err(crate::Error::generic(format!(
                "{} is not a launch caller kind",
                new.caller_kind
            )));
        }
        let now = db_now_conn(conn).await?;
        // Any unique conflict (key, task or session) leaves the existing row:
        // the classification below reads it back.
        let sql = portable_conn(
            conn,
            "INSERT INTO execution_contracts \
               (org_id, contract_id, team_key, digest, document, origins, caller_kind, \
                caller_ref, task_id, session_id, parent_contract_id, idempotency_key, \
                request_digest, principal, scope_workspace, created_at, binding) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(org_id)
            .bind(new.contract_id)
            .bind(new.team_key)
            .bind(new.digest)
            .bind(new.document)
            .bind(new.origins)
            .bind(new.caller_kind)
            .bind(new.caller_ref)
            .bind(new.task_id)
            .bind(new.session_id)
            .bind(new.parent_contract_id)
            .bind(new.idempotency_key)
            .bind(new.request_digest)
            .bind(new.principal)
            .bind(new.scope_workspace)
            .bind(&now)
            .bind(new.binding)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1;
        if inserted {
            return Self::get(conn, org_id, new.contract_id)
                .await?
                .map(ContractInsertOutcome::Inserted)
                .ok_or_else(|| crate::Error::generic("a stored contract is not readable"));
        }
        if let Some(key) = new.idempotency_key {
            if let Some(existing) = Self::by_idempotency_key(conn, org_id, key).await? {
                return Ok(ContractInsertOutcome::IdempotencyKeyTaken(existing));
            }
        }
        let existing = match (new.session_id, new.task_id) {
            (Some(session), _) => Self::for_session(conn, org_id, session).await?,
            (None, Some(task)) => Self::for_task(conn, org_id, task).await?,
            (None, None) => None,
        };
        match existing {
            Some(existing) => Ok(ContractInsertOutcome::SubjectTaken(existing)),
            None => Err(crate::Error::generic(format!(
                "contract {} was not stored and no conflicting contract is readable",
                new.contract_id
            ))),
        }
    }

    /// The contract `contract_id`.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        contract_id: &str,
    ) -> crate::Result<Option<StoredContract>> {
        Self::one(conn, "contract_id = ?", org_id, contract_id).await
    }

    /// The task's own contract (not a child's).
    pub async fn for_task(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        task_id: &str,
    ) -> crate::Result<Option<StoredContract>> {
        Self::one(conn, "task_id = ? AND session_id IS NULL", org_id, task_id).await
    }

    /// The contract a child launch admitted for `session_id`.
    pub async fn for_session(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<StoredContract>> {
        Self::one(conn, "session_id = ?", org_id, session_id).await
    }

    /// The contract stored under an idempotency key.
    pub async fn by_idempotency_key(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        key: &str,
    ) -> crate::Result<Option<StoredContract>> {
        Self::one(conn, "idempotency_key = ?", org_id, key).await
    }

    /// The first session of `task_id` that still exists, in the order the
    /// database numbered the sessions' launch parameters: a number it assigns
    /// as it writes the row and no request carries.
    pub async fn first_session_of_task(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        task_id: &str,
    ) -> crate::Result<Option<FirstTaskSession>> {
        let sql = portable_conn(
            conn,
            "SELECT s.id AS session_id, \
                    COALESCE((SELECT MIN(e.created_at) FROM session_events e \
                               WHERE e.session_id = s.id), '') AS first_event_at, \
                    COALESCE((SELECT MIN(a.assigned_at) FROM hosted_executor_assignments a \
                               WHERE a.session_id = s.id), '') AS placed_at \
             FROM sessions s \
             JOIN task_launch_params p ON p.session_id = s.id \
             WHERE CAST(s.org_id AS TEXT) = ? AND s.task_id = ? \
             ORDER BY p.id LIMIT 1",
        );
        let row = sqlx::query(&sql).bind(org_id).bind(task_id).fetch_optional(&mut *conn).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let times: [String; 2] = [row.try_get("first_event_at")?, row.try_get("placed_at")?];
        Ok(Some(FirstTaskSession {
            session_id: row.try_get("session_id")?,
            recorded_at: times.into_iter().filter(|time| !time.is_empty()).collect(),
        }))
    }

    /// Every contract of `task_id` — its own and its children's — oldest
    /// first.
    pub async fn list_for_task(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        task_id: &str,
    ) -> crate::Result<Vec<StoredContract>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM execution_contracts WHERE org_id = ? AND task_id = ? \
                 ORDER BY created_at, contract_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(task_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// The task contracts (not the children's) admitted under `binding`,
    /// oldest first: the tasks a binding's budget ledger counts. Children are
    /// found through their task.
    pub async fn tasks_for_binding(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding: &str,
    ) -> crate::Result<Vec<StoredContract>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM execution_contracts \
                 WHERE org_id = ? AND binding = ? AND task_id IS NOT NULL AND session_id IS NULL \
                 ORDER BY created_at, contract_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(binding).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }
}
