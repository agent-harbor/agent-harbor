// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable command queue — Durable-Execution-State-and-HA M5 (§4).
//!
//! The `commands` table is the durable work queue between (DB-claimed) session
//! workflows and the executor gateways that own each executor's QUIC connection.
//! A session workflow enqueues a row (idempotent on `command_id`) carrying the
//! canonical fencing tuple `{cell_id, shard_id, shard_epoch}`; the gateway that
//! owns the target executor's connection consumes rows for executors it owns
//! (`FOR UPDATE SKIP LOCKED`), dispatches over the live QUIC connection, and
//! records the result.
//!
//! The full delivery contract (§4 "Command-delivery contract"):
//!
//! - **Claiming.** A gateway claims rows for executors it owns with the same
//!   leaderless `FOR UPDATE SKIP LOCKED` (PostgreSQL) / atomic conditional
//!   `UPDATE` (SQLite) pattern as the operations outbox, setting `claim_owner`
//!   plus a DB-time `claim_deadline`. A dead gateway's claims expire (DB time)
//!   and a peer reclaims them. A row is claimed only through a connection
//!   bound to the row's own organization ([`OwnedExecutor`]): executor ids are
//!   not unique across organizations.
//! - **Ordering.** Per-executor ordering is preserved: claims/dispatches are in
//!   `priority DESC, created_at ASC` order **per `executor_id`**; there is no
//!   global order.
//! - **Cancellation vs delivery.** Cancelling a `queued`/`claimed` command stops
//!   it. A command already `sent` is NOT mutated in flight — it is cancelled by a
//!   follow-up command (the caller enqueues a compensating command).
//! - **Backpressure.** While an executor is disconnected its commands stay
//!   `queued` (the gateway only claims for executors it currently owns); they
//!   are not spun on. They fail to `expires_at`, then `dead_letter`.
//! - **Poison/dead-letter.** `error_class` separates retryable from terminal
//!   failures; a terminal class OR attempt-exhaustion moves the command to
//!   `dead_letter` with an alert, never an infinite retry loop.
//! - **Retention.** Completed rows (and their executor-side dedupe journal) are
//!   retained for a defined window after `completed_at` so a late redelivery
//!   still de-dupes; [`CommandStore::purge_retained`] enforces the window.

use sqlx::{AnyPool, Row, Transaction};

use crate::db_time::{backend_is_postgres, db_now, db_now_conn, db_now_plus};
use crate::dialect::{portable, portable_conn};

/// Default retention window for completed/dead-lettered command rows + their
/// dedupe journal (§4 "Retention"): a late redelivery inside this window still
/// de-dupes. 7 days.
pub const DEFAULT_RETENTION_SECS: i64 = 7 * 24 * 3600;

/// The maximum number of delivery attempts before a command poison/dead-letters
/// (§4 "Poison/dead-letter"). Attempt-exhaustion → `dead_letter` + alert.
pub const DEFAULT_MAX_ATTEMPTS: i64 = 5;

/// Command lifecycle state (`commands.state`, §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
    /// Enqueued, waiting for the owning gateway to claim it.
    Queued,
    /// Claimed by a gateway (claim_owner/claim_deadline set), not yet on the
    /// wire.
    Claimed,
    /// Dispatched over the QUIC connection; awaiting the executor's result.
    Sent,
    Succeeded,
    Failed,
    /// A non-idempotent command whose side effect may or may not have completed
    /// (executor crashed in `started`). Surfaced upstream; needs probe/operator.
    OutcomeUnknown,
    /// Cancelled before delivery (a `queued`/`claimed` command stopped).
    Cancelled,
    /// Attempt-exhausted or terminal `error_class`: parked with an alert, never
    /// retried again.
    DeadLetter,
}

impl CommandState {
    pub fn as_str(&self) -> &'static str {
        match self {
            CommandState::Queued => "queued",
            CommandState::Claimed => "claimed",
            CommandState::Sent => "sent",
            CommandState::Succeeded => "succeeded",
            CommandState::Failed => "failed",
            CommandState::OutcomeUnknown => "outcome_unknown",
            CommandState::Cancelled => "cancelled",
            CommandState::DeadLetter => "dead_letter",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => CommandState::Queued,
            "claimed" => CommandState::Claimed,
            "sent" => CommandState::Sent,
            "succeeded" => CommandState::Succeeded,
            "failed" => CommandState::Failed,
            "outcome_unknown" => CommandState::OutcomeUnknown,
            "cancelled" => CommandState::Cancelled,
            "dead_letter" => CommandState::DeadLetter,
            _ => return None,
        })
    }

    /// `true` for a terminal state no worker should ever re-deliver.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            CommandState::Succeeded
                | CommandState::Failed
                | CommandState::OutcomeUnknown
                | CommandState::Cancelled
                | CommandState::DeadLetter
        )
    }
}

/// Classification of a delivery failure (`commands.error_class`, §4). Drives
/// retry vs dead-letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Transient (connection lost, timeout, executor busy) — retry with backoff.
    Retryable,
    /// Terminal (bad request, permanently rejected, fenced) — dead-letter now.
    Terminal,
}

impl ErrorClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            ErrorClass::Retryable => "retryable",
            ErrorClass::Terminal => "terminal",
        }
    }
}

/// Parameters for enqueueing a command (idempotent on `command_id`).
#[derive(Debug, Clone)]
pub struct EnqueueCommand {
    pub command_id: String,
    pub executor_id: String,
    pub cell_id: String,
    pub shard_id: String,
    pub org_id: String,
    pub shard_epoch: i64,
    pub verb: String,
    /// JSON payload — references to short-lived session-bound secrets, never
    /// long-lived raw credentials (§4 "No long-lived secrets in durable
    /// payloads").
    pub payload: Option<String>,
    /// `false` ⇒ non-idempotent: a completed command's result is retrieved on
    /// redelivery, never re-executed.
    pub idempotent: bool,
    pub priority: i64,
    /// DB-time TTL offset (seconds from `db_now`) after which an undelivered
    /// command dead-letters. `None` ⇒ no TTL.
    pub expires_in_secs: Option<i64>,
}

/// One executor connection a gateway terminates, as the command claim scopes
/// it (§4 "Claiming"): the executor id together with the organization the
/// live connection's validated SVID authorizes.
///
/// An executor id alone does not name one executor. An attested executor id is
/// the cloud instance id the provider chose, not namespaced by organization,
/// and the SVID issuance table does not make it unique, so two organizations
/// can each hold a live connection under the same id. A claim keyed on the id
/// alone let one organization's connection take another organization's
/// command, which the dispatch tenant guard then refused, so the command was
/// never delivered to the organization that enqueued it.
/// [`CommandStore::claim_next_for`] therefore matches the whole pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OwnedExecutor {
    /// The executor whose live connection the gateway terminates.
    pub executor_id: String,
    /// The `commands.org_id` this connection may receive: the tenant its
    /// validated SVID authorizes (on SQLite, the local fleet's tenant). It is
    /// compared with the text the enqueuer stamped exactly, as the dispatch
    /// tenant guard compares it. `None` is an untenanted local or development
    /// connection with no tenant binding at all; it receives that executor's
    /// commands of every organization, which is what the dispatch guard lets
    /// such a connection execute. A hosted gateway always binds a tenant.
    pub org_id: Option<String>,
}

impl OwnedExecutor {
    /// A connection bound to `org_id`, the tenant its SVID authorizes.
    pub fn in_org(executor_id: impl Into<String>, org_id: impl Into<String>) -> Self {
        Self {
            executor_id: executor_id.into(),
            org_id: Some(org_id.into()),
        }
    }

    /// An untenanted local or development connection (see [`Self::org_id`]).
    pub fn untenanted(executor_id: impl Into<String>) -> Self {
        Self {
            executor_id: executor_id.into(),
            org_id: None,
        }
    }
}

/// The connections a claim may serve, grouped by the organization they are
/// bound to (`None`: untenanted), in a stable order. One group per distinct
/// organization keeps the claim predicate as short as the number of
/// organizations, not connections: SQLite refuses an expression deeper than
/// 1000 terms, and a chain of `OR`s is as deep as it is long there.
type OwnedExecutorGroups<'a> = Vec<(Option<&'a str>, Vec<&'a str>)>;

fn group_owned_executors(owned: &[OwnedExecutor]) -> OwnedExecutorGroups<'_> {
    let mut groups: std::collections::BTreeMap<Option<&str>, Vec<&str>> =
        std::collections::BTreeMap::new();
    for executor in owned {
        groups
            .entry(executor.org_id.as_deref())
            .or_default()
            .push(&executor.executor_id);
    }
    groups.into_iter().collect()
}

/// The claim predicate selecting the queued rows the grouped connections may
/// take: `(org_id = … AND executor_id IN (…))` per organization and
/// `executor_id IN (…)` alone for untenanted connections. `placeholder` yields
/// the next bind marker; [`bind_owned_executors`] binds the values in the same
/// order.
fn owned_executor_predicate(
    groups: &OwnedExecutorGroups<'_>,
    mut placeholder: impl FnMut() -> String,
) -> String {
    let disjuncts: Vec<String> = groups
        .iter()
        .map(|(org_id, executor_ids)| {
            let org = org_id.map(|_| placeholder());
            let executors =
                executor_ids.iter().map(|_| placeholder()).collect::<Vec<_>>().join(", ");
            match org {
                Some(org) => format!("(q.org_id = {org} AND q.executor_id IN ({executors}))"),
                None => format!("q.executor_id IN ({executors})"),
            }
        })
        .collect();
    format!("({})", disjuncts.join(" OR "))
}

/// Bind the values of [`owned_executor_predicate`], in its order.
fn bind_owned_executors<'q>(
    mut query: sqlx::query::Query<'q, sqlx::Any, sqlx::any::AnyArguments<'q>>,
    groups: &OwnedExecutorGroups<'q>,
) -> sqlx::query::Query<'q, sqlx::Any, sqlx::any::AnyArguments<'q>> {
    for (org_id, executor_ids) in groups {
        if let Some(org_id) = org_id {
            query = query.bind(*org_id);
        }
        for executor_id in executor_ids {
            query = query.bind(*executor_id);
        }
    }
    query
}

/// A claimed command handed to a gateway for dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedCommand {
    pub command_id: String,
    pub executor_id: String,
    pub cell_id: String,
    pub shard_id: String,
    pub org_id: String,
    pub shard_epoch: i64,
    pub verb: String,
    pub payload: Option<String>,
    pub idempotent: bool,
    pub attempt_count: i64,
}

/// Errors specific to the command store.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("no command with id {0:?}")]
    NotFound(String),
    #[error("command tenant context violation: {0}")]
    TenantContext(String),
    /// A claim-fenced result transition lost the fence: the command is no longer
    /// `claimed`/`sent` under the caller's `claim_owner` (a peer reclaimed it
    /// after the claim expired and re-claimed). The update mutated nothing — the
    /// caller is the stale gateway and must treat this as a no-op, never an
    /// error that clobbers the peer's in-flight state (§4 lost-update /
    /// double-apply).
    #[error("command {0:?} is not owned by the caller at state claimed/sent (claim fence lost)")]
    NotOwner(String),
}

/// Result alias.
pub type CommandResult<T> = std::result::Result<T, CommandError>;

/// Durable command-queue store over the `commands` table.
pub struct CommandStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    org_id: Option<String>,
}

// Read-routing policy (§4): the command queue is claimed + redelivered
// read-after-write (FOR UPDATE SKIP LOCKED on the primary); a replica read
// could re-dispatch an already-claimed command. Strong/primary only.
impl crate::connection::RoutedReads for CommandStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl<'a> CommandStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
            org_id: None,
        }
    }

    /// Construct a request-scoped command store fixed to an authenticated org.
    /// Cross-org gateway claiming remains available only through [`Self::new`]
    /// on the explicitly classified worker database.
    pub fn for_database(database: &'a crate::Database, org_id: &str) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            org_id: Some(org_id.to_string()),
        }
    }

    async fn begin_operation(&self) -> CommandResult<Transaction<'a, sqlx::Any>> {
        if let (Some(database), Some(org_id)) = (self.database, self.org_id.as_deref()) {
            database.begin_tenant_tx(org_id).await.map_err(|error| match error {
                crate::Error::Database(error) => CommandError::Db(error),
                other => CommandError::TenantContext(other.to_string()),
            })
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    fn require_worker_scope(&self, operation: &str) -> CommandResult<()> {
        if self.database.is_some() {
            return Err(CommandError::TenantContext(format!(
                "cross-org worker operation {operation:?} is unavailable to request-scoped stores"
            )));
        }
        Ok(())
    }

    /// Enqueue a command as a standalone committed write (idempotent on
    /// `command_id`). A repeat is a no-op (never a duplicate row), so a workflow
    /// retrying after a crash does not double-enqueue.
    pub async fn enqueue(&self, cmd: &EnqueueCommand) -> CommandResult<()> {
        if self.org_id.as_deref().is_some_and(|org_id| org_id != cmd.org_id) {
            return Err(CommandError::TenantContext(
                "enqueue org does not match authenticated tenant".to_string(),
            ));
        }
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        Self::enqueue_in_tx(&mut tx, cmd, &now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Enqueue a command **inside an open transaction** so it commits atomically
    /// with the caller's session-workflow state change. Idempotent on
    /// `command_id`. `now` is the DB-time timestamp the caller computed before
    /// opening the txn.
    pub(crate) async fn enqueue_in_tx(
        tx: &mut Transaction<'_, sqlx::Any>,
        cmd: &EnqueueCommand,
        now: &str,
    ) -> CommandResult<()> {
        Self::insert_in_tx(tx, cmd, now).await.map(|_| ())
    }

    /// [`Self::enqueue_in_tx`], answering whether the row was new.
    async fn insert_in_tx(
        tx: &mut Transaction<'_, sqlx::Any>,
        cmd: &EnqueueCommand,
        now: &str,
    ) -> CommandResult<bool> {
        // expires_at is computed relative to `now` so it stays DB-time anchored.
        let expires_at: Option<String> = cmd.expires_in_secs.map(|secs| add_secs_iso(now, secs));
        let sql = portable_conn(
            tx,
            r#"
            INSERT INTO commands
                (command_id, executor_id, cell_id, shard_id, org_id, shard_epoch,
                 verb, payload, idempotent, state, attempt_count, priority,
                 expires_at, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', 0, ?, ?, ?)
            ON CONFLICT(command_id) DO NOTHING
            "#,
        );
        let inserted = sqlx::query(&sql)
            .bind(&cmd.command_id)
            .bind(&cmd.executor_id)
            .bind(&cmd.cell_id)
            .bind(&cmd.shard_id)
            .bind(&cmd.org_id)
            .bind(cmd.shard_epoch)
            .bind(&cmd.verb)
            .bind(&cmd.payload)
            .bind(i64::from(cmd.idempotent))
            .bind(cmd.priority)
            .bind(&expires_at)
            .bind(now)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        Ok(inserted > 0)
    }

    /// **Claim the next deliverable command for one of the executors this
    /// gateway owns (§4).** Returns `None` when none are due. The claim is atomic
    /// — `FOR UPDATE SKIP LOCKED` on PostgreSQL, an atomic conditional `UPDATE`
    /// on SQLite — so exactly one gateway takes each row.
    ///
    /// Only `queued` rows whose `next_attempt_at` is due, that are NOT past
    /// `expires_at`, and whose `(executor_id, org_id)` matches one of the
    /// connections in `owned_executors` ([`OwnedExecutor`]) are considered: a
    /// connection receives only the commands of the organization its SVID
    /// authorizes, so another organization's command under the same executor
    /// id stays `queued` for that organization's own connection. The claimed
    /// row moves to `claimed` with this gateway's `claim_owner`/`claim_deadline`
    /// (DB time) and `attempt_count` bumped.
    ///
    /// **Selection is weighted-fair across orgs, not bare priority/FIFO** (§4
    /// "Weighted fair dispatch across orgs … Age-based anti-starvation").
    /// Among the deliverable rows the candidate order is:
    ///
    /// 1. **Anti-starvation first** — any row older than
    ///    [`crate::operations::antistarve_secs`] in DB time is preferred so an
    ///    old command is eventually served regardless of org or priority.
    /// 2. **Priority** (`priority DESC`) — the workflow-assigned urgency.
    /// 3. **Weighted-fair across orgs** — the org with the FEWEST commands
    ///    currently in flight (`claimed`/`sent`) leads, so one org flooding the
    ///    queue cannot monopolize the gateway while other orgs wait.
    /// 4. **Oldest-first** (`created_at ASC`) within the chosen org.
    ///
    /// **Backpressure:** an executor not in `owned_executors` (e.g. currently
    /// disconnected) is never claimed — its commands stay `queued`, not spun on.
    ///
    /// The organization predicate lives here, in the claim, and not in the
    /// row-level security policy through which the hosted executor gateway
    /// reads `commands`: the gateway serves every organization, cannot sign an
    /// organization context, and holds no EXECUTE on the tenant-context
    /// function, so its policy is deliberately constant-true.
    pub async fn claim_next_for(
        &self,
        gateway_node: &str,
        owned_executors: &[OwnedExecutor],
        claim_ttl_secs: i64,
    ) -> CommandResult<Option<ClaimedCommand>> {
        self.require_worker_scope("claim_next_for")?;
        if owned_executors.is_empty() {
            return Ok(None);
        }
        let groups = group_owned_executors(owned_executors);
        let now = db_now(self.pool).await?;
        let claim_deadline = db_now_plus(self.pool, claim_ttl_secs).await?;
        // DB-time cutoff before which a row counts as "starving" and jumps the
        // weighted-fair ordering (host-clock independent).
        let starve_cutoff = db_now_plus(self.pool, -crate::operations::antistarve_secs()).await?;

        // First, expire any commands past their TTL → dead_letter (so they are
        // not eligible and surface the alert). Bounded, cheap.
        self.dead_letter_expired(&now).await?;

        // Reclaim commands whose gateway claim has expired (a dead gateway):
        // flip them back to queued so this (or any) gateway can re-claim.
        self.reclaim_expired_claims(&now).await?;

        if backend_is_postgres(self.pool).await? {
            // Postgres: SELECT … FOR UPDATE SKIP LOCKED inside the UPDATE.
            // $1..$4 are gateway/claim_deadline/now/starve_cutoff; the owned
            // connections, grouped by organization, start at $5.
            let mut idx = 5;
            let owned = owned_executor_predicate(&groups, || {
                let p = format!("${idx}");
                idx += 1;
                p
            });
            let sql = format!(
                r#"
                UPDATE commands SET
                    state = 'claimed',
                    claim_owner = $1,
                    claim_deadline = $2,
                    attempt_count = attempt_count + 1
                WHERE command_id = (
                    SELECT q.command_id FROM commands q
                     WHERE q.state = 'queued'
                       AND {owned}
                       AND (q.next_attempt_at IS NULL OR q.next_attempt_at <= $3)
                       AND (q.expires_at IS NULL OR q.expires_at > $3)
                     ORDER BY
                       CASE WHEN q.created_at <= $4 THEN 0 ELSE 1 END ASC,
                       q.priority DESC,
                       (SELECT COUNT(*) FROM commands r
                          WHERE r.org_id = q.org_id
                            AND r.state IN ('claimed','sent')) ASC,
                       q.created_at ASC
                     FOR UPDATE SKIP LOCKED
                     LIMIT 1
                )
                RETURNING command_id, executor_id, cell_id, shard_id, org_id,
                          shard_epoch, verb, payload, idempotent, attempt_count
                "#
            );
            let q = sqlx::query(&sql)
                .bind(gateway_node)
                .bind(&claim_deadline)
                .bind(&now)
                .bind(&starve_cutoff);
            let row = bind_owned_executors(q, &groups).fetch_optional(self.pool).await?;
            return row.as_ref().map(row_to_claimed).transpose();
        }

        // SQLite: serialized writers — pick a candidate then guard-claim it.
        let owned = owned_executor_predicate(&groups, || "?".to_string());
        for _ in 0..32 {
            let select_sql = format!(
                r#"
                SELECT q.command_id FROM commands q
                 WHERE q.state = 'queued'
                   AND {owned}
                   AND (q.next_attempt_at IS NULL OR q.next_attempt_at <= ?)
                   AND (q.expires_at IS NULL OR q.expires_at > ?)
                 ORDER BY
                   CASE WHEN q.created_at <= ? THEN 0 ELSE 1 END ASC,
                   q.priority DESC,
                   (SELECT COUNT(*) FROM commands r
                      WHERE r.org_id = q.org_id
                        AND r.state IN ('claimed','sent')) ASC,
                   q.created_at ASC
                 LIMIT 1
                "#
            );
            let sel = bind_owned_executors(sqlx::query(&select_sql), &groups)
                .bind(&now)
                .bind(&now)
                .bind(&starve_cutoff);
            let candidate: Option<String> = sel
                .fetch_optional(self.pool)
                .await?
                .map(|r| r.try_get::<String, _>("command_id"))
                .transpose()?;

            let Some(cmd_id) = candidate else {
                return Ok(None);
            };

            let affected = sqlx::query(
                r#"
                UPDATE commands SET
                    state = 'claimed',
                    claim_owner = ?,
                    claim_deadline = ?,
                    attempt_count = attempt_count + 1
                 WHERE command_id = ? AND state = 'queued'
                "#,
            )
            .bind(gateway_node)
            .bind(&claim_deadline)
            .bind(&cmd_id)
            .execute(self.pool)
            .await?
            .rows_affected();

            if affected > 0 {
                let row = sqlx::query(
                    r#"
                    SELECT command_id, executor_id, cell_id, shard_id, org_id,
                           shard_epoch, verb, payload, idempotent, attempt_count
                      FROM commands WHERE command_id = ?
                    "#,
                )
                .bind(&cmd_id)
                .fetch_one(self.pool)
                .await?;
                return Ok(Some(row_to_claimed(&row)?));
            }
            // Lost the race; try the next candidate.
        }
        Ok(None)
    }

    /// Extend the claim `gateway_node` holds on an in-flight command to
    /// `claim_ttl_secs` from now (DB time). Returns `false` when the gateway no
    /// longer holds it (another node reclaimed it, or it finished).
    ///
    /// A long-running command (`ExecuteAgent` waits for the agent to exit) is
    /// dispatched on a task of its own and outlives its initial claim; the
    /// gateway renews the claim while the call is in flight, so a live gateway's
    /// command is never reclaimed and redelivered by a peer, and a dead
    /// gateway's claim still expires (§4).
    pub async fn renew_claim(
        &self,
        command_id: &str,
        gateway_node: &str,
        claim_ttl_secs: i64,
    ) -> CommandResult<bool> {
        self.require_worker_scope("renew_claim")?;
        let claim_deadline = db_now_plus(self.pool, claim_ttl_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE commands SET claim_deadline = ?
             WHERE command_id = ? AND claim_owner = ? AND state IN ('claimed', 'sent')
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&claim_deadline)
            .bind(command_id)
            .bind(gateway_node)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Mark a claimed command `sent` (dispatched over the wire, awaiting result).
    /// Fenced on `claim_owner` so only the holder advances it. Returns `true`
    /// when it applied.
    pub async fn mark_sent(&self, command_id: &str, gateway_node: &str) -> CommandResult<bool> {
        self.require_worker_scope("mark_sent")?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE commands SET state = 'sent'
             WHERE command_id = ? AND claim_owner = ? AND state = 'claimed'
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(command_id)
            .bind(gateway_node)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Mark a command `succeeded`, recording the JSON result and `completed_at`
    /// (DB time). Clears the claim.
    ///
    /// `gateway_node` is the `claim_owner` the gateway claimed the command
    /// under. The transition is **fenced** on it: it applies only while the
    /// command is still `claimed`/`sent` under that owner, so a slow gateway
    /// whose claim already expired (and was reclaimed + re-claimed by a peer)
    /// cannot clobber the peer's in-flight state — it gets
    /// [`CommandError::NotOwner`] and is a no-op (§4).
    pub async fn mark_succeeded(
        &self,
        command_id: &str,
        result: Option<&str>,
        gateway_node: &str,
    ) -> CommandResult<()> {
        self.set_terminal(
            command_id,
            CommandState::Succeeded,
            result,
            None,
            true,
            Some(gateway_node),
        )
        .await
    }

    /// Mark a command `outcome_unknown` — a non-idempotent command whose side
    /// effect may have happened (executor crashed in `started`). Surfaced
    /// upstream; never auto-re-executed. Fenced on `claim_owner` (see
    /// [`mark_succeeded`](Self::mark_succeeded)).
    pub async fn mark_outcome_unknown(
        &self,
        command_id: &str,
        result: Option<&str>,
        gateway_node: &str,
    ) -> CommandResult<()> {
        self.set_terminal(
            command_id,
            CommandState::OutcomeUnknown,
            result,
            None,
            true,
            Some(gateway_node),
        )
        .await
    }

    /// Record a delivery failure (§4 "Poison/dead-letter"). A `Terminal`
    /// `error_class`, or attempt-exhaustion (`attempt_count + 1 >= max_attempts`),
    /// moves the command to `dead_letter` with an alert; a `Retryable` failure
    /// requeues it behind a DB-time backoff. Returns the resulting state.
    ///
    /// The dead-letter-vs-requeue decision and the write are a SINGLE conditional
    /// `UPDATE` (no read-then-write race), **fenced** on `gateway_node` +
    /// `state IN ('claimed','sent')`: a stale gateway whose claim was already
    /// reclaimed cannot decide on a stale `attempt_count`, double-count an
    /// attempt, or clobber the peer's state — it is a [`CommandError::NotOwner`]
    /// no-op (§3/#4). The resulting state is read back from the row the fenced
    /// UPDATE produced.
    pub async fn record_failure(
        &self,
        command_id: &str,
        error_class: ErrorClass,
        max_attempts: i64,
        backoff_secs: i64,
        result: Option<&str>,
        gateway_node: &str,
    ) -> CommandResult<CommandState> {
        self.require_worker_scope("record_failure")?;
        let now = db_now(self.pool).await?;
        let next = add_secs_iso(&now, backoff_secs);
        // ONE conditional UPDATE folds the dead-letter-vs-requeue decision (so a
        // concurrent reclaim cannot make us act on a stale attempt_count) AND the
        // claim-owner fence. A `Terminal` error always dead-letters; a retryable
        // error dead-letters iff this attempt (attempt_count + 1, since
        // attempt_count was bumped at claim time) reaches max_attempts, else it
        // requeues behind the DB-time backoff. `completed_at` is set only on the
        // terminal branch.
        let terminal = matches!(error_class, ErrorClass::Terminal);
        let sql = portable(
            self.pool,
            r#"
            UPDATE commands SET
                state = CASE
                    WHEN ? OR attempt_count >= ? THEN 'dead_letter'
                    ELSE 'queued' END,
                next_attempt_at = CASE
                    WHEN ? OR attempt_count >= ? THEN next_attempt_at
                    ELSE ? END,
                completed_at = CASE
                    WHEN ? OR attempt_count >= ? THEN ?
                    ELSE completed_at END,
                claim_owner = NULL,
                claim_deadline = NULL,
                error_class = ?,
                result = COALESCE(?, result)
             WHERE command_id = ? AND claim_owner = ?
               AND state IN ('claimed', 'sent')
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(terminal)
            .bind(max_attempts)
            .bind(terminal)
            .bind(max_attempts)
            .bind(&next)
            .bind(terminal)
            .bind(max_attempts)
            .bind(&now)
            .bind(error_class.as_str())
            .bind(result)
            .bind(command_id)
            .bind(gateway_node)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(CommandError::NotOwner(command_id.to_string()));
        }
        // Read back the state the single UPDATE produced (dead_letter | queued).
        let state = self
            .state_of(command_id)
            .await?
            .ok_or_else(|| CommandError::NotFound(command_id.to_string()))?;
        if state == CommandState::DeadLetter {
            tracing::error!(
                component = "command-store",
                command_id = %command_id,
                error_class = %error_class.as_str(),
                "M5 ALERT: command dead-lettered (terminal error_class or attempts exhausted); not retried"
            );
        }
        Ok(state)
    }

    /// Enqueue a credentialed command together with its credential grant, in
    /// one transaction (`crate::executor_credential_grants`).
    ///
    /// `cmd.payload` carries the grant's reference and no credential value.
    /// The command is inserted (idempotent on `command_id`) and, when it is new
    /// or still `queued`, its payload and its grant become this dispatch's:
    /// the payload replaces the stored one and `grant` replaces any earlier
    /// grant of the command, so a recovered dispatch never leaves a stale
    /// reference redeemable. A command already claimed, delivered or finished
    /// keeps both (its executor may hold the earlier reference), and nothing
    /// is written.
    ///
    /// A credentialed command must carry an expiry: its grant expires with it.
    pub async fn enqueue_with_credential_grant(
        &self,
        cmd: &EnqueueCommand,
        grant: &crate::NewCredentialGrant<'_>,
    ) -> CommandResult<crate::CredentialGrantInstall> {
        if self.org_id.as_deref().is_some_and(|org_id| org_id != cmd.org_id) {
            return Err(CommandError::TenantContext(
                "enqueue org does not match authenticated tenant".to_string(),
            ));
        }
        if cmd.expires_in_secs.is_none() {
            return Err(CommandError::TenantContext(
                "a credentialed command must expire: its credential grant expires with it"
                    .to_string(),
            ));
        }
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let inserted = Self::insert_in_tx(&mut tx, cmd, &now).await?;
        let installed = if inserted {
            true
        } else {
            let sql = portable_conn(
                tx.as_mut(),
                "UPDATE commands SET payload = ? WHERE command_id = ? AND state = 'queued'",
            );
            sqlx::query(&sql)
                .bind(&cmd.payload)
                .bind(&cmd.command_id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                > 0
        };
        if !installed {
            tx.commit().await?;
            return Ok(crate::CredentialGrantInstall::Kept);
        }
        crate::executor_credential_grants::upsert_grant_in_tx(
            &mut tx,
            &cmd.command_id,
            &cmd.org_id,
            &cmd.executor_id,
            grant,
            &now,
        )
        .await?;
        tx.commit().await?;
        Ok(crate::CredentialGrantInstall::Installed)
    }

    /// Replace the payload of a command that is still `queued`, i.e. not yet
    /// claimed for delivery. Returns whether it applied.
    ///
    /// A non-idempotent launch keeps one command id across a server restart,
    /// so the restarted server's enqueue finds the row the stopped one wrote.
    /// Credentials minted for a dispatch belong to that dispatch: while the
    /// command still waits for delivery, the current dispatch's payload
    /// replaces the stale one. A command already claimed or delivered is never
    /// changed.
    pub async fn replace_queued_payload(
        &self,
        command_id: &str,
        payload: &str,
    ) -> CommandResult<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE commands SET payload = ? WHERE command_id = ? AND state = 'queued'",
        );
        let affected = sqlx::query(&sql)
            .bind(payload)
            .bind(command_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected > 0)
    }

    /// Replace the payload of a FINISHED command (any terminal state) with
    /// `payload`, which the caller derives from the original with every
    /// credential value removed. Returns whether it applied.
    ///
    /// A finished command delivers nothing again, so it keeps no credential:
    /// "a durable queue row must never become a standing credential store"
    /// (Durable-Execution-State-and-HA.md §4, "No long-lived secrets in
    /// durable payloads"). A command still in flight is never changed.
    pub async fn redact_finished_payload(
        &self,
        command_id: &str,
        payload: &str,
    ) -> CommandResult<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE commands SET payload = ? WHERE command_id = ? \
             AND state IN ('succeeded','failed','outcome_unknown','cancelled','dead_letter')",
        );
        let affected = sqlx::query(&sql)
            .bind(payload)
            .bind(command_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected > 0)
    }

    /// **Cancellation vs delivery (§4).** Cancel a `queued`/`claimed` command
    /// (it stops). A command already `sent` is NOT mutated in flight — this call
    /// returns `false` for it, and the caller must enqueue a follow-up
    /// (compensating) command instead. Returns `true` when the cancel applied.
    pub async fn cancel(&self, command_id: &str) -> CommandResult<bool> {
        self.require_worker_scope("cancel")?;
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE commands SET state = 'cancelled', completed_at = ?,
                                claim_owner = NULL, claim_deadline = NULL
             WHERE command_id = ? AND state IN ('queued', 'claimed')
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(command_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Move every command past its `expires_at` (and still in flight) to
    /// `dead_letter` (§4 "Backpressure" → TTL → dead-letter). Returns the count.
    pub async fn dead_letter_expired(&self, now: &str) -> CommandResult<u64> {
        self.require_worker_scope("dead_letter_expired")?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE commands SET state = 'dead_letter', error_class = 'expired',
                                completed_at = ?
             WHERE state IN ('queued', 'claimed')
               AND expires_at IS NOT NULL AND expires_at <= ?
            "#,
        )
        .await?;
        let affected =
            sqlx::query(&sql).bind(now).bind(now).execute(self.pool).await?.rows_affected();
        if affected > 0 {
            tracing::warn!(
                component = "command-store",
                count = affected,
                "M5 ALERT: commands dead-lettered on TTL expiry (executor absent past expires_at)"
            );
        }
        Ok(affected)
    }

    /// Reclaim commands whose gateway claim has expired in DB time (a dead
    /// gateway): flip `claimed`/`sent` rows back to `queued` so a peer can
    /// re-claim and REDELIVER them. The executor-side dedupe prevents double
    /// execution on redelivery. Returns the count.
    pub async fn reclaim_expired_claims(&self, now: &str) -> CommandResult<u64> {
        self.require_worker_scope("reclaim_expired_claims")?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE commands SET state = 'queued', claim_owner = NULL,
                                claim_deadline = NULL
             WHERE state IN ('claimed', 'sent')
               AND claim_deadline IS NOT NULL AND claim_deadline < ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql).bind(now).execute(self.pool).await?.rows_affected();
        Ok(affected)
    }

    /// Retention purge (§4): delete completed/dead-lettered command rows older
    /// than `retention_secs` after `completed_at`. Returns the count deleted.
    pub async fn purge_retained(&self, retention_secs: i64) -> CommandResult<u64> {
        self.require_worker_scope("purge_retained")?;
        let cutoff = db_now_plus(self.pool, -retention_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            DELETE FROM commands
             WHERE completed_at IS NOT NULL AND completed_at < ?
               AND state IN ('succeeded','failed','outcome_unknown','cancelled','dead_letter')
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql).bind(&cutoff).execute(self.pool).await?.rows_affected();
        Ok(affected)
    }

    async fn set_terminal(
        &self,
        command_id: &str,
        state: CommandState,
        result: Option<&str>,
        error_class: Option<ErrorClass>,
        clear_claim: bool,
        owner: Option<&str>,
    ) -> CommandResult<()> {
        self.require_worker_scope("set_terminal")?;
        let now = db_now(self.pool).await?;
        let claim_clause = if clear_claim {
            ", claim_owner = NULL, claim_deadline = NULL"
        } else {
            ""
        };
        // When an owner is given, fence the transition on the claim: only the
        // gateway that still holds the `claimed`/`sent` command may take it
        // terminal, so a stale gateway's late mark cannot clobber a peer that
        // reclaimed and re-claimed the command (§4 lost-update / double-apply).
        let fence = if owner.is_some() {
            " AND claim_owner = ? AND state IN ('claimed', 'sent')"
        } else {
            ""
        };
        let sql = portable(
            self.pool,
            &format!(
                r#"
            UPDATE commands
               SET state = ?,
                   result = COALESCE(?, result),
                   error_class = COALESCE(?, error_class),
                   completed_at = ?{claim_clause}
             WHERE command_id = ?{fence}
            "#
            ),
        )
        .await?;
        let mut q = sqlx::query(&sql)
            .bind(state.as_str())
            .bind(result)
            .bind(error_class.map(|e| e.as_str()))
            .bind(&now)
            .bind(command_id);
        if let Some(o) = owner {
            q = q.bind(o);
        }
        let affected = q.execute(self.pool).await?.rows_affected();
        if affected == 0 {
            return Err(if owner.is_some() {
                CommandError::NotOwner(command_id.to_string())
            } else {
                CommandError::NotFound(command_id.to_string())
            });
        }
        Ok(())
    }

    /// Read a command's state.
    pub async fn state_of(&self, command_id: &str) -> CommandResult<Option<CommandState>> {
        let mut tx = self.begin_operation().await?;
        let org_predicate = if self.org_id.is_some() {
            " AND CAST(org_id AS TEXT) = ?"
        } else {
            ""
        };
        let template = format!("SELECT state FROM commands WHERE command_id = ?{org_predicate}");
        let sql = portable_conn(tx.as_mut(), &template);
        let mut query = sqlx::query(&sql).bind(command_id);
        if let Some(org_id) = self.org_id.as_deref() {
            query = query.bind(org_id);
        }
        let row = query.fetch_optional(tx.as_mut()).await?;
        let state = match row {
            None => None,
            Some(row) => CommandState::from_str(&row.try_get::<String, _>("state")?),
        };
        tx.commit().await?;
        Ok(state)
    }

    /// The verb and payload of the command `command_id`, when it is a command
    /// for `executor_id` of `org_id`: what the gateway delivered, read back so
    /// that a later request on the same connection can be checked against it.
    /// A session-scoped executor identity may redeem only its own session's
    /// credentials (Executor-Enrollment §3.1.1), and the session a grant is
    /// for is the session its command's request names. The gateway runs it
    /// on its own login, whose policy on `commands` is organization-agnostic,
    /// so the executor and the organization are part of the predicate.
    pub async fn delivery_of(
        &self,
        command_id: &str,
        executor_id: &str,
        org_id: &str,
    ) -> CommandResult<Option<(String, Option<String>)>> {
        let sql = portable(
            self.pool,
            "SELECT verb, payload FROM commands \
             WHERE command_id = ? AND executor_id = ? AND CAST(org_id AS TEXT) = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(command_id)
            .bind(executor_id)
            .bind(org_id)
            .fetch_optional(self.pool)
            .await?;
        row.map(|row| -> CommandResult<_> { Ok((row.try_get("verb")?, row.try_get("payload")?)) })
            .transpose()
    }

    /// Read a command's recorded result blob.
    pub async fn result_of(&self, command_id: &str) -> CommandResult<Option<String>> {
        let mut tx = self.begin_operation().await?;
        let org_predicate = if self.org_id.is_some() {
            " AND CAST(org_id AS TEXT) = ?"
        } else {
            ""
        };
        let template = format!("SELECT result FROM commands WHERE command_id = ?{org_predicate}");
        let sql = portable_conn(tx.as_mut(), &template);
        let mut query = sqlx::query(&sql).bind(command_id);
        if let Some(org_id) = self.org_id.as_deref() {
            query = query.bind(org_id);
        }
        let row = query.fetch_optional(tx.as_mut()).await?;
        let result = match row {
            None => None,
            Some(row) => row.try_get::<Option<String>, _>("result")?,
        };
        tx.commit().await?;
        Ok(result)
    }

    /// Read a command's current attempt count (test/metrics support).
    pub async fn attempt_count_of(&self, command_id: &str) -> CommandResult<Option<i64>> {
        self.require_worker_scope("attempt_count_of")?;
        let sql = portable(
            self.pool,
            "SELECT attempt_count FROM commands WHERE command_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(command_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row.try_get::<i64, _>("attempt_count")?)),
        }
    }

    /// Test/harness support: force a command's `claim_deadline` to a DB-time
    /// value `offset_secs` from `db_now` (negative = past) so a test can model a
    /// dead gateway's in-flight claim expiring without sleeping. The deadline is
    /// still DB-time. Production never needs this — the claim TTL handles it.
    pub async fn set_claim_deadline_for_test(
        &self,
        command_id: &str,
        offset_secs: i64,
    ) -> CommandResult<()> {
        self.require_worker_scope("set_claim_deadline_for_test")?;
        let deadline = db_now_plus(self.pool, offset_secs).await?;
        let sql = portable(
            self.pool,
            "UPDATE commands SET claim_deadline = ? WHERE command_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(&deadline).bind(command_id).execute(self.pool).await?;
        Ok(())
    }

    /// Test/harness support: force a command's `created_at` to a DB-time value
    /// `offset_secs` from `db_now` (negative = into the past), so a test can
    /// model an aged/starving command for the weighted-fair anti-starvation
    /// path without sleeping. Production never needs this.
    pub async fn set_created_at_for_test(
        &self,
        command_id: &str,
        offset_secs: i64,
    ) -> CommandResult<()> {
        self.require_worker_scope("set_created_at_for_test")?;
        let ts = db_now_plus(self.pool, offset_secs).await?;
        let sql = portable(
            self.pool,
            "UPDATE commands SET created_at = ? WHERE command_id = ?",
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&ts)
            .bind(command_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(CommandError::NotFound(command_id.to_string()));
        }
        Ok(())
    }

    /// Count commands in a state for an executor (test/metrics support).
    pub async fn count_in_state(
        &self,
        executor_id: &str,
        state: CommandState,
    ) -> CommandResult<i64> {
        self.require_worker_scope("count_in_state")?;
        let sql = portable(
            self.pool,
            "SELECT COUNT(*) AS n FROM commands WHERE executor_id = ? AND state = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(executor_id)
            .bind(state.as_str())
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get::<i64, _>("n")?)
    }
}

/// Add `secs` to an ISO-8601 millisecond UTC string by parsing + reformatting.
/// Used for `expires_at`/`next_attempt_at` derived from a DB-time `now` value so
/// the result stays byte-comparable with the table's TEXT columns. `secs` may be
/// negative.
fn add_secs_iso(iso: &str, secs: i64) -> String {
    use chrono::{DateTime, Duration, Utc};
    match DateTime::parse_from_rfc3339(iso) {
        Ok(dt) => {
            let shifted = dt.with_timezone(&Utc) + Duration::seconds(secs);
            shifted.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
        }
        // If the DB-time string ever fails to parse, fall back to the input so a
        // command without a usable expiry simply has no effective TTL movement.
        Err(_) => iso.to_string(),
    }
}

fn row_to_claimed(row: &sqlx::any::AnyRow) -> CommandResult<ClaimedCommand> {
    Ok(ClaimedCommand {
        command_id: row.try_get("command_id")?,
        executor_id: row.try_get("executor_id")?,
        cell_id: row.try_get("cell_id")?,
        shard_id: row.try_get("shard_id")?,
        org_id: row.try_get("org_id")?,
        shard_epoch: row.try_get("shard_epoch")?,
        verb: row.try_get("verb")?,
        payload: row.try_get("payload")?,
        idempotent: row.try_get::<i64, _>("idempotent")? != 0,
        attempt_count: row.try_get("attempt_count")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    fn cmd(id: &str, exec: &str) -> EnqueueCommand {
        EnqueueCommand {
            command_id: id.to_string(),
            executor_id: exec.to_string(),
            cell_id: "c".to_string(),
            shard_id: "org:session:0".to_string(),
            org_id: "org".to_string(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: None,
            idempotent: true,
            priority: 0,
            expires_in_secs: None,
        }
    }

    /// The live connection of `exec` bound to the org every [`cmd`] carries.
    fn owns(exec: &str) -> [OwnedExecutor; 1] {
        [OwnedExecutor::in_org(exec, "org")]
    }

    /// Batch 11b: an executor id is not unique across organizations, so a
    /// connection receives only the commands of the organization its SVID
    /// authorizes. Another organization's command under the same id stays
    /// queued for that organization's own connection — never claimed, never
    /// dead-lettered. An untenanted (local/development) connection keeps
    /// receiving the executor's commands of every organization.
    #[tokio::test]
    async fn claim_is_scoped_to_the_connection_org_of_a_shared_executor_id() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        let mut for_a = cmd("for-a", "shared");
        for_a.org_id = "org-a".to_string();
        let mut for_b = cmd("for-b", "shared");
        for_b.org_id = "org-b".to_string();
        // A's command is older, so an id-only claim would hand it to B first.
        store.enqueue(&for_a).await.unwrap();
        store.enqueue(&for_b).await.unwrap();

        let b_connection = [OwnedExecutor::in_org("shared", "org-b")];
        let claimed = store.claim_next_for("gw-b", &b_connection, 60).await.unwrap();
        assert_eq!(
            claimed.map(|c| (c.command_id, c.org_id)),
            Some(("for-b".into(), "org-b".into()))
        );
        assert!(
            store.claim_next_for("gw-b", &b_connection, 60).await.unwrap().is_none(),
            "org B's connection must never claim org A's command"
        );
        assert_eq!(
            store.state_of("for-a").await.unwrap(),
            Some(CommandState::Queued)
        );

        let a_connection = [OwnedExecutor::in_org("shared", "org-a")];
        let claimed = store.claim_next_for("gw-a", &a_connection, 60).await.unwrap();
        assert_eq!(
            claimed.map(|c| (c.command_id, c.org_id)),
            Some(("for-a".into(), "org-a".into()))
        );
        assert_eq!(
            store.count_in_state("shared", CommandState::DeadLetter).await.unwrap(),
            0
        );

        // The org match is exact text, as the dispatch guard compares it.
        let mut upper = cmd("upper", "shared");
        upper.org_id = "ORG-A".to_string();
        store.enqueue(&upper).await.unwrap();
        assert!(store.claim_next_for("gw-a", &a_connection, 60).await.unwrap().is_none());

        // An untenanted connection is not org-scoped.
        let local = [OwnedExecutor::untenanted("shared")];
        let claimed = store.claim_next_for("gw-local", &local, 60).await.unwrap();
        assert_eq!(claimed.map(|c| c.command_id), Some("upper".to_string()));

        // No connection at all claims nothing.
        assert!(store.claim_next_for("gw-none", &[], 60).await.unwrap().is_none());
    }

    /// A gateway terminating thousands of connections still claims: the
    /// connections are grouped per organization, so the predicate does not grow
    /// one `OR` term per connection (SQLite refuses expressions deeper than
    /// 1000 terms).
    #[tokio::test]
    async fn claim_serves_a_gateway_with_thousands_of_connections() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("last", "e2999")).await.unwrap();
        let owned: Vec<OwnedExecutor> = (0..3000)
            .map(|i| {
                OwnedExecutor::in_org(format!("e{i}"), if i % 2 == 0 { "org-even" } else { "org" })
            })
            .collect();
        let claimed = store.claim_next_for("g1", &owned, 60).await.unwrap();
        assert_eq!(claimed.map(|c| c.command_id), Some("last".to_string()));
    }

    #[tokio::test]
    async fn enqueue_claim_dispatch_succeed_roundtrip_idempotent() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("k1", "e1")).await.unwrap();
        // Idempotent on command_id.
        store.enqueue(&cmd("k1", "e1")).await.unwrap();
        assert_eq!(
            store.state_of("k1").await.unwrap(),
            Some(CommandState::Queued)
        );

        // A gateway that does NOT own e1 claims nothing (backpressure).
        assert!(store.claim_next_for("g1", &owns("other"), 60).await.unwrap().is_none());

        // The owning gateway claims it.
        let c = store.claim_next_for("g1", &owns("e1"), 60).await.unwrap().expect("claim");
        assert_eq!(c.command_id, "k1");
        assert_eq!(c.attempt_count, 1);
        assert_eq!(
            store.state_of("k1").await.unwrap(),
            Some(CommandState::Claimed)
        );

        // No second claim while claimed.
        assert!(store.claim_next_for("g1", &owns("e1"), 60).await.unwrap().is_none());

        assert!(store.mark_sent("k1", "g1").await.unwrap());
        store.mark_succeeded("k1", Some(r#"{"ok":true}"#), "g1").await.unwrap();
        assert_eq!(
            store.state_of("k1").await.unwrap(),
            Some(CommandState::Succeeded)
        );
        assert_eq!(
            store.result_of("k1").await.unwrap().as_deref(),
            Some(r#"{"ok":true}"#)
        );
    }

    /// Batch S1: a dispatch replaces the payload of its command only while the
    /// command still waits for delivery (a recovered dispatch's credentials
    /// replace the stopped process's), and a command keeps no credential once
    /// it is finished. A command in flight is never changed.
    #[tokio::test]
    async fn only_a_queued_payload_is_replaced_and_only_a_finished_one_is_redacted() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        let mut first = cmd("k1", "e1");
        first.payload = Some("stale".to_string());
        store.enqueue(&first).await.unwrap();
        assert!(
            !store.redact_finished_payload("k1", "redacted").await.unwrap(),
            "a queued command is not finished"
        );
        assert!(store.replace_queued_payload("k1", "fresh").await.unwrap());

        let claimed = store.claim_next_for("g1", &owns("e1"), 60).await.unwrap().expect("claim");
        assert_eq!(claimed.payload.as_deref(), Some("fresh"));
        assert!(
            !store.replace_queued_payload("k1", "late").await.unwrap(),
            "a claimed command is never changed"
        );
        assert!(
            !store.redact_finished_payload("k1", "redacted").await.unwrap(),
            "a claimed command is in flight"
        );
        assert!(store.mark_sent("k1", "g1").await.unwrap());
        assert!(!store.replace_queued_payload("k1", "late").await.unwrap());
        assert!(
            !store.redact_finished_payload("k1", "redacted").await.unwrap(),
            "a sent command is in flight"
        );

        store.mark_succeeded("k1", Some("{}"), "g1").await.unwrap();
        assert!(store.redact_finished_payload("k1", "redacted").await.unwrap());
        let payload: Option<String> =
            sqlx::query_scalar("SELECT payload FROM commands WHERE command_id = 'k1'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(payload.as_deref(), Some("redacted"));
        assert_eq!(
            store.result_of("k1").await.unwrap().as_deref(),
            Some("{}"),
            "redaction leaves the result alone"
        );
    }

    #[tokio::test]
    async fn per_executor_priority_order() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        let mut low = cmd("low", "e1");
        low.priority = 0;
        let mut high = cmd("high", "e1");
        high.priority = 10;
        store.enqueue(&low).await.unwrap();
        store.enqueue(&high).await.unwrap();
        let c = store.claim_next_for("g1", &owns("e1"), 60).await.unwrap().unwrap();
        assert_eq!(c.command_id, "high", "higher priority claimed first");
    }

    #[tokio::test]
    async fn cancel_queued_but_not_sent() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("q", "e1")).await.unwrap();
        assert!(store.cancel("q").await.unwrap());
        assert_eq!(
            store.state_of("q").await.unwrap(),
            Some(CommandState::Cancelled)
        );

        // A sent command cannot be cancelled in flight.
        store.enqueue(&cmd("s", "e1")).await.unwrap();
        store.claim_next_for("g1", &owns("e1"), 60).await.unwrap();
        store.mark_sent("s", "g1").await.unwrap();
        assert!(
            !store.cancel("s").await.unwrap(),
            "sent command is not cancelled in flight"
        );
    }

    #[tokio::test]
    async fn terminal_error_dead_letters_immediately() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("t", "e1")).await.unwrap();
        store.claim_next_for("g1", &owns("e1"), 60).await.unwrap();
        let st = store
            .record_failure(
                "t",
                ErrorClass::Terminal,
                5,
                1,
                Some(r#"{"e":"bad"}"#),
                "g1",
            )
            .await
            .unwrap();
        assert_eq!(st, CommandState::DeadLetter);
    }

    #[tokio::test]
    async fn retryable_requeues_then_dead_letters_when_exhausted() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("r", "e1")).await.unwrap();
        // Attempt 1.
        store.claim_next_for("g1", &owns("e1"), 60).await.unwrap();
        let st = store
            .record_failure("r", ErrorClass::Retryable, 2, 0, None, "g1")
            .await
            .unwrap();
        assert_eq!(st, CommandState::Queued, "retryable requeues");
        // Attempt 2 reaches max_attempts → dead-letter.
        store.claim_next_for("g1", &owns("e1"), 60).await.unwrap();
        let st = store
            .record_failure("r", ErrorClass::Retryable, 2, 0, None, "g1")
            .await
            .unwrap();
        assert_eq!(
            st,
            CommandState::DeadLetter,
            "attempts exhausted → dead-letter"
        );
    }

    #[tokio::test]
    async fn expired_claim_is_reclaimed() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("x", "e1")).await.unwrap();
        // Claim with a negative TTL so the claim is already expired in DB time.
        store.claim_next_for("g-dead", &owns("e1"), -10).await.unwrap();
        assert_eq!(
            store.state_of("x").await.unwrap(),
            Some(CommandState::Claimed)
        );
        // A peer's claim pass first reclaims the expired claim, then takes it.
        let c = store.claim_next_for("g-new", &owns("e1"), 60).await.unwrap();
        assert!(
            c.is_some(),
            "a peer reclaims the dead gateway's expired claim"
        );
        assert_eq!(c.unwrap().attempt_count, 2, "attempt bumped on redelivery");
    }

    /// A live gateway keeps its claim on a long call alive: an extended claim
    /// survives the reclaim pass that would otherwise redeliver it, while a
    /// stale owner — whose claim a peer already took — extends nothing.
    #[tokio::test]
    async fn an_extended_claim_is_not_reclaimed_and_only_its_owner_extends_it() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("long", "e1")).await.unwrap();
        // Claimed with an already-expired TTL: without a keep-alive the next
        // pass would reclaim it.
        store.claim_next_for("A", &owns("e1"), -10).await.unwrap().expect("A claims");
        assert!(store.mark_sent("long", "A").await.unwrap());
        assert!(store.renew_claim("long", "A", 60).await.unwrap());
        assert!(
            store.claim_next_for("B", &owns("e1"), 60).await.unwrap().is_none(),
            "an extended claim is not reclaimed and redelivered"
        );
        assert_eq!(
            store.state_of("long").await.unwrap(),
            Some(CommandState::Sent)
        );
        assert!(
            !store.renew_claim("long", "B", 60).await.unwrap(),
            "only the claim's owner extends it"
        );

        // Once A's claim lapses and B takes it, A extends nothing.
        store.set_claim_deadline_for_test("long", -10).await.unwrap();
        store.claim_next_for("B", &owns("e1"), 60).await.unwrap().expect("B re-claims");
        assert!(!store.renew_claim("long", "A", 60).await.unwrap());
        store.mark_succeeded("long", Some("{}"), "B").await.unwrap();
        assert!(
            !store.renew_claim("long", "B", 60).await.unwrap(),
            "a finished command holds no claim to extend"
        );
    }

    /// Fix #3: after a peer reclaims + re-claims an expired-claim command, the
    /// original (stale) gateway's late `mark_succeeded` is fenced (NotOwner /
    /// no-op) and the row reflects the PEER's state, never the loser's.
    #[tokio::test]
    async fn terminal_transition_is_claim_fenced() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("cf", "e1")).await.unwrap();
        // Gateway A claims with an already-expired TTL (slow/dead gateway), sends.
        store.claim_next_for("A", &owns("e1"), -10).await.unwrap().expect("A claims");
        assert!(store.mark_sent("cf", "A").await.unwrap());
        // Peer B reclaims the expired claim and re-claims it.
        let b = store.claim_next_for("B", &owns("e1"), 60).await.unwrap().expect("B re-claims");
        assert_eq!(b.command_id, "cf");

        // A's late terminal write is fenced — it is the stale owner now.
        let stale = store.mark_succeeded("cf", Some(r#"{"by":"A"}"#), "A").await;
        assert!(
            matches!(stale, Err(CommandError::NotOwner(_))),
            "got {stale:?}"
        );
        assert_eq!(
            store.state_of("cf").await.unwrap(),
            Some(CommandState::Claimed)
        );

        // B's terminal write (it holds the live claim) applies.
        store.mark_succeeded("cf", Some(r#"{"by":"B"}"#), "B").await.unwrap();
        assert_eq!(
            store.state_of("cf").await.unwrap(),
            Some(CommandState::Succeeded)
        );
        assert_eq!(
            store.result_of("cf").await.unwrap().as_deref(),
            Some(r#"{"by":"B"}"#)
        );
    }

    /// Fix #4: `record_failure` is fenced on the claim too — a stale gateway's
    /// late failure cannot double-count an attempt or dead-letter the peer's
    /// re-claimed command. The single conditional UPDATE dead-letters exactly
    /// once when the (already-claimed) attempt reaches max.
    #[tokio::test]
    async fn record_failure_is_claim_fenced_and_atomic() {
        let db = Database::open_in_memory().await.unwrap();
        let store = CommandStore::new(db.pool());
        store.enqueue(&cmd("rf", "e1")).await.unwrap();
        // A claims with expired TTL; B reclaims + re-claims.
        store.claim_next_for("A", &owns("e1"), -10).await.unwrap().expect("A claims");
        let b = store.claim_next_for("B", &owns("e1"), 60).await.unwrap().expect("B re-claims");
        assert_eq!(b.attempt_count, 2, "attempt bumped once per actual claim");

        // A's stale failure is a fenced no-op (does NOT touch attempt/state).
        let stale = store.record_failure("rf", ErrorClass::Retryable, 5, 0, None, "A").await;
        assert!(
            matches!(stale, Err(CommandError::NotOwner(_))),
            "got {stale:?}"
        );
        assert_eq!(
            store.attempt_count_of("rf").await.unwrap(),
            Some(2),
            "no double-count"
        );
        assert_eq!(
            store.state_of("rf").await.unwrap(),
            Some(CommandState::Claimed)
        );

        // B's failure with max_attempts=2 and the already-bumped attempt_count=2
        // dead-letters exactly once via the single conditional UPDATE.
        let st = store
            .record_failure("rf", ErrorClass::Retryable, 2, 0, None, "B")
            .await
            .unwrap();
        assert_eq!(
            st,
            CommandState::DeadLetter,
            "attempts exhausted → dead-letter once"
        );
        assert_eq!(
            store.state_of("rf").await.unwrap(),
            Some(CommandState::DeadLetter)
        );
    }
}
