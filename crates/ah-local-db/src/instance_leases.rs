// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable instance-lease store — Durable-Execution-State-and-HA M1.
//!
//! An **instance lease** is the durable record of "AH asked a substrate to
//! create something that must eventually be destroyed" (one row per
//! provisioned unit: cloud VM, devcontainer, pod, Nomad alloc, local VM).
//! It is the single source of truth for cleanup and the join key for the
//! reconciler/reaper. The schema is migrated by
//! `20260618000002_add_instance_leases.up.sql`; see that file and
//! `specs/Durable-Execution-State-and-HA.md` §1/§2/§4 for the design.
//!
//! The [`LeaseStore`] enforces the three crash-safe write-ahead invariants:
//!
//! - **I1 — Intent before action.** [`LeaseStore::intend`] inserts a
//!   `creating, desired=running` row and **commits** it. Callers MUST call
//!   `intend()` and let it return *before* invoking the substrate create, so
//!   a crash during create always leaves a durable trace.
//! - **I2 — Tag idempotency.** [`owner_tags`] / [`lease_tags`] build the
//!   `lease_id` + `ah-owner=<deployment-id>` tag map every adapter stamps
//!   into its create request, so the reconciler can match a discovered
//!   resource back to its lease by tag even if `vm_id` was never persisted.
//! - **I3 — Confirm before terminal.** [`LeaseStore::mark_terminated`]
//!   refuses (returns [`LeaseError::NotConfirmedGone`] and mutates nothing)
//!   unless the caller passes proof the substrate confirmed the resource is
//!   gone.
//!
//! All operations are **idempotent on `lease_id`**: a repeated `intend()` is
//! a no-op (not a duplicate row), and the `mark_*` transitions are
//! conditional updates that converge on the target state.

use std::collections::BTreeMap;

use sqlx::{Any, AnyPool, Row, Transaction};

use crate::connection::TenantTransactionContext;
use crate::dialect::portable_conn;

/// Lease lifecycle state machine (observed `state`), §2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LeaseState {
    /// Intent recorded, substrate create not yet committed.
    Intended,
    /// `intend()` committed; the substrate create is in flight (I1).
    Creating,
    /// Enrollment/health observed.
    Running,
    /// managed_executor_host only: stop requested, observed stopping.
    Stopping,
    /// managed_executor_host only: provisioned-but-stopped.
    Stopped,
    /// Teardown started.
    Draining,
    /// Delete issued, awaiting confirmation.
    Terminating,
    /// Substrate confirmed gone (I3) — terminal.
    Terminated,
    /// Create failed / lease released for retry — terminal.
    Failed,
}

impl LeaseState {
    /// The canonical lowercase string stored in the DB.
    pub fn as_str(&self) -> &'static str {
        match self {
            LeaseState::Intended => "intended",
            LeaseState::Creating => "creating",
            LeaseState::Running => "running",
            LeaseState::Stopping => "stopping",
            LeaseState::Stopped => "stopped",
            LeaseState::Draining => "draining",
            LeaseState::Terminating => "terminating",
            LeaseState::Terminated => "terminated",
            LeaseState::Failed => "failed",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "intended" => LeaseState::Intended,
            "creating" => LeaseState::Creating,
            "running" => LeaseState::Running,
            "stopping" => LeaseState::Stopping,
            "stopped" => LeaseState::Stopped,
            "draining" => LeaseState::Draining,
            "terminating" => LeaseState::Terminating,
            "terminated" => LeaseState::Terminated,
            "failed" => LeaseState::Failed,
            _ => return None,
        })
    }
}

/// The goal the reconciler drives a lease toward (`desired`), §2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesiredState {
    Running,
    /// Valid ONLY for `managed_executor_host` leases (§2).
    Stopped,
    Terminated,
}

impl DesiredState {
    pub fn as_str(&self) -> &'static str {
        match self {
            DesiredState::Running => "running",
            DesiredState::Stopped => "stopped",
            DesiredState::Terminated => "terminated",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "running" => DesiredState::Running,
            "stopped" => DesiredState::Stopped,
            "terminated" => DesiredState::Terminated,
            _ => return None,
        })
    }
}

/// Which kind of resource a lease tracks (§2). A single
/// `running|terminated`-only model cannot represent a provisioned-but-stopped
/// host, so the lease carries its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LeaseKind {
    /// Ephemeral per-session VM/microVM: `running → terminated` only.
    /// `desired=stopped` is INVALID for this kind.
    SessionInstance,
    /// Tenant-dedicated capacity with the full `running ⇄ stopped` +
    /// `→ terminated` lifecycle.
    ManagedExecutorHost,
}

impl LeaseKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            LeaseKind::SessionInstance => "session_instance",
            LeaseKind::ManagedExecutorHost => "managed_executor_host",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "session_instance" => LeaseKind::SessionInstance,
            "managed_executor_host" => LeaseKind::ManagedExecutorHost,
            _ => return None,
        })
    }

    /// Whether this lease kind supports the stop/stopped lifecycle.
    pub fn supports_stop(&self) -> bool {
        matches!(self, LeaseKind::ManagedExecutorHost)
    }
}

/// Errors specific to lease-store invariant enforcement.
#[derive(Debug, thiserror::Error)]
pub enum LeaseError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),

    #[error("no lease with lease_id {0:?}")]
    NotFound(String),

    /// I3 violation guard: `mark_terminated` was called without proof the
    /// substrate confirmed the resource is gone. Nothing was mutated.
    #[error(
        "refusing to mark lease {lease_id:?} terminated: substrate has not confirmed the resource is gone (I3)"
    )]
    NotConfirmedGone { lease_id: String },

    /// §2 guard: `desired=stopped` is only valid for `managed_executor_host`.
    #[error(
        "desired=stopped is invalid for a session_instance lease ({lease_id:?}); only managed_executor_host supports stop/stopped"
    )]
    StopNotSupported { lease_id: String },

    /// An organization-scoped store ([`LeaseStore::for_org`]) was asked to act
    /// outside its organization: an intent naming another organization, or a
    /// lease id that is already held by a lease the organization cannot see.
    /// Nothing was written.
    #[error("lease tenant context violation: {0}")]
    TenantContext(String),
}

/// Result alias for lease-store operations.
pub type LeaseResult<T> = std::result::Result<T, LeaseError>;

/// Parameters for [`LeaseStore::intend`] (I1). Minimal identity required to
/// record intent before the substrate create call.
#[derive(Debug, Clone)]
pub struct IntendParams {
    /// ULID/UUID; also the `lease_id` tag stamped into the substrate (I2).
    pub lease_id: String,
    pub org_id: String,
    /// The active team the lease is scoped to (OT5). `None` ⇒ org-level: the
    /// lease is not attributed to any team. This is a NULLABLE app-layer
    /// sub-scope — write the REAL active team (from the request's OT2
    /// `TeamContext`) when present, `None` for an org-level handoff. It is never
    /// the org id (`org_id` is the isolation key); do NOT overload it.
    pub team_id: Option<String>,
    pub orchestrator: String,
    pub lease_kind: LeaseKind,
    pub session_id: Option<String>,
    pub session_group_id: Option<String>,
    pub shard_id: Option<String>,
    pub region: Option<String>,
    /// JSON blob: instance type, image ref, starting-point id, etc.
    pub attributes: Option<String>,
    /// The lease's hard deadline (ISO-8601 UTC, the form of `created_at`):
    /// a `session_instance` lease's start plus the maximum session lifetime
    /// (Executor-Enrollment §3.1.1, K2, decision D5). The reaper terminates
    /// the lease past it and revokes the session's SVIDs. `None` for a
    /// `managed_executor_host` lease, and for a session instance whose
    /// launcher names no deadline: the reaper then takes `created_at` plus
    /// the maximum session lifetime ([`session_instance_deadline`]).
    pub expires_at: Option<String>,
}

/// A full instance-lease row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceLease {
    pub lease_id: String,
    pub org_id: String,
    pub session_id: Option<String>,
    pub session_group_id: Option<String>,
    pub orchestrator: String,
    pub lease_kind: LeaseKind,
    pub state: LeaseState,
    pub desired: DesiredState,
    pub cloud_resource_uri: Option<String>,
    pub vm_id: Option<String>,
    pub executor_id: Option<String>,
    pub region: Option<String>,
    /// The active team the lease is scoped to (OT5). `None` ⇒ org-level /
    /// unattributed (a NULL `team_id` column). Never the org id.
    pub team_id: Option<String>,
    pub shard_id: Option<String>,
    pub last_seen_at: Option<String>,
    pub attributes: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// The lease's hard deadline ([`IntendParams::expires_at`]).
    pub expires_at: Option<String>,
}

/// The reserved tag key carrying the deployment id every AH-created resource
/// is stamped with (I2), so the reconciler can enumerate "everything this AH
/// deployment owns".
pub const AH_OWNER_TAG: &str = "ah-owner";
/// The reserved tag key carrying the lease id (I2): the join key that lets
/// reconciliation match a discovered substrate resource back to its lease.
pub const AH_LEASE_TAG: &str = "ah-lease-id";

/// Build the owner-only tag map (`ah-owner=<deployment-id>`). Shared by all
/// adapters; used when enumerating everything a deployment owns.
pub fn owner_tags(deployment_id: &str) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    tags.insert(AH_OWNER_TAG.to_string(), deployment_id.to_string());
    tags
}

/// Build the full create-request tag map (`ah-owner` + `ah-lease-id`) that
/// every adapter MUST stamp into the substrate create request (invariant I2).
/// Any caller-supplied `extra` tags are merged in (reserved keys win).
pub fn lease_tags(
    deployment_id: &str,
    lease_id: &str,
    extra: impl IntoIterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let mut tags: BTreeMap<String, String> = extra.into_iter().collect();
    tags.insert(AH_OWNER_TAG.to_string(), deployment_id.to_string());
    tags.insert(AH_LEASE_TAG.to_string(), lease_id.to_string());
    tags
}

/// Durable instance-lease store. Holds an `AnyPool` so the same code path
/// runs over SQLite (local single-node) and PostgreSQL (HA).
///
/// A store has one of two scopes, following the [`crate::CommandStore`]
/// model:
///
/// - **Unscoped** ([`LeaseStore::new`]): every statement runs in a plain
///   transaction on the pool and names leases by `lease_id` alone. This is the
///   local single-node store and the deployment-wide reconciler's working set
///   ([`LeaseStore::list_active_by_orchestrator`] spans every organization).
///   In a hosted database `instance_leases` is under forced row-level
///   security, so an unscoped store on the request login sees no lease at all
///   and can write none.
/// - **Organization-scoped** ([`LeaseStore::for_org`]): every operation opens
///   one transaction, establishes the authenticated organization context in it
///   through the caller's [`TenantTransactionContext`] (the platform's signed
///   `set_org_context` in hosted serving), and runs all of its statements
///   there. Every statement also carries `org_id = <the store's org>`, so the
///   scope holds on SQLite, where there is no row-level security, and a lease
///   of another organization is indistinguishable from a missing one:
///   [`LeaseError::NotFound`], never success.
///   (`specs/Hosted-Tenant-Isolation.md`, design rule 1.)
pub struct LeaseStore<'a> {
    pool: &'a AnyPool,
    tenant: Option<LeaseTenantScope<'a>>,
}

/// The organization an [`LeaseStore::for_org`] store is fixed to, and the
/// provider that proves it to the database inside each transaction.
struct LeaseTenantScope<'a> {
    context: &'a dyn TenantTransactionContext,
    org_id: String,
}

// Read-routing policy (§4): lease state is in the strong-read set — reaping,
// renewal, and fencing all read-after-write the same lease rows, so a replica
// read could reap a still-live lease or skip a stale one.
impl crate::connection::RoutedReads for LeaseStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

/// The extra predicate every organization-scoped statement carries. It is a
/// constant (never interpolated from data); the organization id is bound.
const ORG_PREDICATE: &str = " AND org_id = ?";

impl<'a> LeaseStore<'a> {
    /// Construct an unscoped store over the given connection pool: the local
    /// single-node store, or an explicitly classified cross-organization
    /// worker. Hosted request paths use [`Self::for_org`].
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool, tenant: None }
    }

    /// Construct a store fixed to one authenticated organization. Each
    /// operation runs in its own transaction with `context` establishing
    /// `org_id` first, so on a hosted database every statement is evaluated
    /// against the forced tenant policy of that organization.
    pub fn for_org(
        pool: &'a AnyPool,
        context: &'a dyn TenantTransactionContext,
        org_id: &str,
    ) -> Self {
        Self {
            pool,
            tenant: Some(LeaseTenantScope {
                context,
                org_id: org_id.to_string(),
            }),
        }
    }

    /// The organization this store is fixed to (`None` for an unscoped store).
    pub fn org_id(&self) -> Option<&str> {
        self.tenant.as_ref().map(|scope| scope.org_id.as_str())
    }

    /// Open the transaction one logical operation runs in, with the
    /// organization context established first when the store is scoped.
    async fn begin(&self) -> LeaseResult<Transaction<'static, Any>> {
        let mut tx = self.pool.begin().await?;
        if let Some(scope) = &self.tenant {
            scope.context.establish(&mut tx, &scope.org_id).await?;
        }
        Ok(tx)
    }

    /// `ORG_PREDICATE` for a scoped store, nothing for an unscoped one.
    fn org_predicate(&self) -> &'static str {
        if self.tenant.is_some() {
            ORG_PREDICATE
        } else {
            ""
        }
    }

    /// Bind the store's organization as the final placeholder of a statement
    /// built with [`Self::org_predicate`].
    fn bind_org<'q>(
        &self,
        query: sqlx::query::Query<'q, Any, sqlx::any::AnyArguments<'q>>,
    ) -> sqlx::query::Query<'q, Any, sqlx::any::AnyArguments<'q>> {
        match &self.tenant {
            Some(scope) => query.bind(scope.org_id.clone()),
            None => query,
        }
    }

    /// **I1 — Intent before action.** Insert a `creating, desired=running`
    /// row and commit it. The caller MUST let this return *before* invoking
    /// the substrate create, so a crash during create always leaves a durable
    /// trace the reconciler can resolve by tag.
    ///
    /// Idempotent on `lease_id`: a repeat call with the same id is a no-op
    /// (the existing row is left untouched), never a duplicate.
    ///
    /// On an organization-scoped store the intent must name the store's
    /// organization, and the lease must be visible to it once the insert ran:
    /// `ON CONFLICT DO NOTHING` would otherwise report success for a lease id
    /// that another organization already holds, and the caller would go on to
    /// create a substrate resource no lease of its own records.
    pub async fn intend(&self, params: &IntendParams) -> LeaseResult<()> {
        if self.org_id().is_some_and(|org_id| params.org_id != org_id) {
            return Err(LeaseError::TenantContext(format!(
                "intent for lease {:?} names another organization than the store's",
                params.lease_id
            )));
        }
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        // `INSERT ... ON CONFLICT DO NOTHING` makes the write idempotent on
        // the `lease_id` primary key, on both SQLite and PostgreSQL. The
        // transaction commits before this function returns, satisfying I1 —
        // there is no later step in this function that could leave the row
        // un-committed.
        let sql = portable_conn(
            &mut tx,
            r#"
            INSERT INTO instance_leases
                (lease_id, org_id, session_id, session_group_id,
                 orchestrator, lease_kind, state, desired,
                 region, team_id, shard_id, attributes,
                 created_at, updated_at, expires_at)
            VALUES (?, ?, ?, ?, ?, ?, 'creating', 'running', ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(lease_id) DO NOTHING
            "#,
        );
        sqlx::query(&sql)
            .bind(&params.lease_id)
            .bind(&params.org_id)
            .bind(&params.session_id)
            .bind(&params.session_group_id)
            .bind(&params.orchestrator)
            .bind(params.lease_kind.as_str())
            .bind(&params.region)
            .bind(&params.team_id)
            .bind(&params.shard_id)
            .bind(&params.attributes)
            .bind(&now)
            .bind(&now)
            .bind(&params.expires_at)
            .execute(&mut *tx)
            .await?;
        if self.tenant.is_some() && self.count_in(&mut tx, &params.lease_id).await? == 0 {
            // Nothing was inserted and no lease of this organization holds the
            // id: it belongs to a lease this organization cannot see. Roll back
            // (dropping the transaction) and refuse.
            return Err(LeaseError::TenantContext(format!(
                "lease id {:?} is held by a lease outside this organization",
                params.lease_id
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record that **no substrate resource exists, or may ever be created,**
    /// under `params.lease_id`, by inserting a terminal lease row for it:
    /// `state = terminated`, `desired = terminated`, no substrate identity.
    /// Returns `true` when this call inserted the row, `false` when a lease
    /// with that id already exists (in any organization). Nothing is written
    /// in the `false` case.
    ///
    /// This is the repair for an executor record whose provisioning never
    /// reached its lease intent (I1): the caller may conclude "no host was
    /// ever created" from a `true` result only, because
    ///
    /// - `lease_id` is the relation's primary key, and a uniqueness check sees
    ///   every row whatever row-level security hides from the caller, so a
    ///   successful insert proves that no lease of **any** organization holds
    ///   the id. (Absence from the caller's own view proves nothing:
    ///   `specs/Hosted-Tenant-Isolation.md`, design rule 9.)
    /// - a substrate create runs only after a committed [`Self::intend`] for
    ///   the same id, and no serving principal can delete a lease, so a lease
    ///   id no row holds has never had a create issued for it;
    /// - the inserted row fences out a create still in flight: its later
    ///   `intend` is an idempotent no-op on this row, and the provisioner
    ///   must refuse to create on a lease that is not
    ///   `creating`/`desired=running` (the platform orchestrator does).
    ///
    /// On an organization-scoped store the row must name the store's
    /// organization, exactly as for [`Self::intend`].
    pub async fn withdraw_unprovisioned(&self, params: &IntendParams) -> LeaseResult<bool> {
        if self.org_id().is_some_and(|org_id| params.org_id != org_id) {
            return Err(LeaseError::TenantContext(format!(
                "withdrawal of lease {:?} names another organization than the store's",
                params.lease_id
            )));
        }
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        // `ON CONFLICT DO NOTHING` (rather than a plain INSERT) keeps a lost
        // race from aborting the caller's transaction on PostgreSQL; the
        // affected-row count is what distinguishes the two outcomes.
        let sql = portable_conn(
            &mut tx,
            r#"
            INSERT INTO instance_leases
                (lease_id, org_id, session_id, session_group_id,
                 orchestrator, lease_kind, state, desired,
                 region, team_id, shard_id, attributes,
                 created_at, updated_at, expires_at)
            VALUES (?, ?, ?, ?, ?, ?, 'terminated', 'terminated', ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(lease_id) DO NOTHING
            "#,
        );
        let inserted = sqlx::query(&sql)
            .bind(&params.lease_id)
            .bind(&params.org_id)
            .bind(&params.session_id)
            .bind(&params.session_group_id)
            .bind(&params.orchestrator)
            .bind(params.lease_kind.as_str())
            .bind(&params.region)
            .bind(&params.team_id)
            .bind(&params.shard_id)
            .bind(&params.attributes)
            .bind(&now)
            .bind(&now)
            .bind(&params.expires_at)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if inserted != 1 {
            // A lease already holds the id; dropping the transaction rolls
            // back (there is nothing to roll back, but nothing is committed).
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Record the substrate identity once the create returns it. Idempotent:
    /// safe to call repeatedly with the same values. Only fills the identity
    /// columns; it does not advance `state` (that is `mark_running`'s job).
    pub async fn record_substrate_id(
        &self,
        lease_id: &str,
        vm_id: Option<&str>,
        cloud_resource_uri: Option<&str>,
    ) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET vm_id = ?, \
                        cloud_resource_uri = ?, \
                        updated_at = ? \
                  WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(
                sqlx::query(&sql).bind(vm_id).bind(cloud_resource_uri).bind(&now).bind(lease_id),
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(LeaseError::NotFound(lease_id.to_string()));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Move the lease to `running` once enrollment/health is observed (I3's
    /// twin: `running` is only entered after health is confirmed). Optionally
    /// links the enrolled `executor_id`. Idempotent: a lease already in a
    /// terminal state is not regressed.
    pub async fn mark_running(&self, lease_id: &str, executor_id: Option<&str>) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET state = 'running', \
                        executor_id = COALESCE(?, executor_id), \
                        last_seen_at = ?, \
                        updated_at = ? \
                  WHERE lease_id = ? \
                    AND state NOT IN ('terminated', 'failed'){}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(sqlx::query(&sql).bind(executor_id).bind(&now).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            // Either the lease does not exist, or it is already terminal
            // (idempotent no-op). Distinguish so callers get a clear error
            // for a genuinely-missing lease.
            self.ensure_exists_in(&mut tx, lease_id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Set `desired=terminated` (the reconciler will drive teardown). This is
    /// the goal change; the substrate delete + confirmation happen separately
    /// and only then does [`Self::mark_terminated`] move `state` terminal (I3).
    /// Idempotent.
    pub async fn mark_desired_terminated(&self, lease_id: &str) -> LeaseResult<()> {
        self.set_desired(lease_id, DesiredState::Terminated).await
    }

    /// Set `desired=stopped` for a `managed_executor_host` lease. Rejects the
    /// transition for a `session_instance` lease (§2) without mutating
    /// anything. Idempotent for hosts.
    pub async fn mark_desired_stopped(&self, lease_id: &str) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let lease = self
            .get_in(&mut tx, lease_id)
            .await?
            .ok_or_else(|| LeaseError::NotFound(lease_id.to_string()))?;
        if !lease.lease_kind.supports_stop() {
            return Err(LeaseError::StopNotSupported {
                lease_id: lease_id.to_string(),
            });
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET desired = 'stopped', \
                        updated_at = ? \
                  WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        self.bind_org(sqlx::query(&sql).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// **I3 — Confirm before terminal.** Move the lease to `terminated`
    /// **only** when `confirmed_gone` is true (the substrate's delete returned
    /// success, or a later `list` no longer shows the resource). If the
    /// substrate has NOT confirmed the resource is gone, this returns
    /// [`LeaseError::NotConfirmedGone`] and mutates **nothing** — never an
    /// optimistic terminal.
    ///
    /// Idempotent on `lease_id`: re-confirming an already-`terminated` lease
    /// is a no-op, not a duplicate or an error.
    pub async fn mark_terminated(&self, lease_id: &str, confirmed_gone: bool) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        if !confirmed_gone {
            // Guard FIRST, before any write, so a non-confirmed call can never
            // leave a half-applied terminal state.
            self.ensure_exists_in(&mut tx, lease_id).await?;
            return Err(LeaseError::NotConfirmedGone {
                lease_id: lease_id.to_string(),
            });
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET state = 'terminated', \
                        updated_at = ? \
                  WHERE lease_id = ? \
                    AND state <> 'terminated'{}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(sqlx::query(&sql).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            // Already terminated (idempotent no-op) or missing — disambiguate.
            self.ensure_exists_in(&mut tx, lease_id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Move the lease to `failed` (e.g. a `creating` lease past TTL with no
    /// matching resource; the operations ledger reported the create `failed`).
    /// Idempotent; does not regress an already-`terminated` lease.
    pub async fn mark_failed(&self, lease_id: &str) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET state = 'failed', \
                        updated_at = ? \
                  WHERE lease_id = ? \
                    AND state NOT IN ('terminated', 'failed'){}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(sqlx::query(&sql).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            self.ensure_exists_in(&mut tx, lease_id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Move a `managed_executor_host` lease to observed `stopping` (the
    /// reconciler issued the substrate stop; it is not yet confirmed
    /// stopped). Rejects the transition for a `session_instance` lease (§2)
    /// without mutating anything. Idempotent; never regresses a terminal
    /// lease.
    pub async fn mark_stopping(&self, lease_id: &str) -> LeaseResult<()> {
        self.set_host_state(lease_id, "stopping").await
    }

    /// Move a `managed_executor_host` lease to observed `stopped` (the
    /// substrate confirmed the host is stopped). The host is NOT terminated
    /// and MUST NOT be reaped — a later `desired=running` returns it to
    /// `running` (§2/§3). Rejects the transition for a `session_instance`
    /// lease without mutating anything. Idempotent.
    pub async fn mark_stopped(&self, lease_id: &str) -> LeaseResult<()> {
        self.set_host_state(lease_id, "stopped").await
    }

    /// Shared body for [`Self::mark_stopping`]/[`Self::mark_stopped`]: the stop
    /// lifecycle applies ONLY to `managed_executor_host` leases.
    async fn set_host_state(&self, lease_id: &str, state: &str) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let lease = self
            .get_in(&mut tx, lease_id)
            .await?
            .ok_or_else(|| LeaseError::NotFound(lease_id.to_string()))?;
        if !lease.lease_kind.supports_stop() {
            return Err(LeaseError::StopNotSupported {
                lease_id: lease_id.to_string(),
            });
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET state = ?, \
                        updated_at = ? \
                  WHERE lease_id = ? \
                    AND state NOT IN ('terminated', 'failed'){}",
                self.org_predicate()
            ),
        );
        self.bind_org(sqlx::query(&sql).bind(state).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Set `desired=running` (start a `managed_executor_host` back up, or
    /// (re)assert the goal for a `session_instance`). Idempotent; does not
    /// touch the observed `state` — the reconciler drives `state→running`.
    pub async fn mark_desired_running(&self, lease_id: &str) -> LeaseResult<()> {
        self.set_desired(lease_id, DesiredState::Running).await
    }

    /// Shared body for the unconditional goal changes
    /// ([`Self::mark_desired_terminated`], [`Self::mark_desired_running`]).
    async fn set_desired(&self, lease_id: &str, desired: DesiredState) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET desired = ?, \
                        updated_at = ? \
                  WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(sqlx::query(&sql).bind(desired.as_str()).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(LeaseError::NotFound(lease_id.to_string()));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Renew the reconciler's "last confirmed alive" timestamp for a lease
    /// (the resource is present and its session/executor is live, §3). Does
    /// not change `state`/`desired`. Idempotent.
    pub async fn set_last_seen(&self, lease_id: &str) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET last_seen_at = ?, \
                        updated_at = ? \
                  WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(sqlx::query(&sql).bind(&now).bind(&now).bind(lease_id))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(LeaseError::NotFound(lease_id.to_string()));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Backdate a lease's `created_at` (and `updated_at`) to DB-now plus
    /// `offset_secs` (use a negative offset to make a `creating` lease provably
    /// past its create-TTL). Test-only helper: it uses DB time so the resulting
    /// age is correct regardless of any host/DB clock skew (the reconciler's
    /// create-TTL check is the consumer). Mirrors the `set_deadline_for_test`
    /// hooks on the shard / gateway / command stores.
    pub async fn set_created_at_for_test(
        &self,
        lease_id: &str,
        offset_secs: i64,
    ) -> LeaseResult<()> {
        let mut tx = self.begin().await?;
        let ts = crate::db_time::db_now_plus_conn(tx.as_mut(), offset_secs).await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE instance_leases \
                    SET created_at = ?, \
                        updated_at = ? \
                  WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        let affected = self
            .bind_org(sqlx::query(&sql).bind(&ts).bind(&ts).bind(lease_id))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(LeaseError::NotFound(lease_id.to_string()));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Read a single lease by id. On an organization-scoped store a lease of
    /// another organization reads as `None`.
    pub async fn get(&self, lease_id: &str) -> LeaseResult<Option<InstanceLease>> {
        let mut tx = self.begin().await?;
        let lease = self.get_in(&mut tx, lease_id).await?;
        tx.commit().await?;
        Ok(lease)
    }

    /// List every lease for one orchestrator that is NOT in a terminal
    /// state (`terminated`/`failed`). This is the reconciler's working set
    /// for a `(provider, account, region)` inventory pass: it diffs these
    /// against the tagged `list` of live substrate resources (§3). Ordered
    /// by `lease_id` for deterministic, restart-stable iteration. An unscoped
    /// store lists every organization's leases; an organization-scoped store
    /// lists only its own.
    pub async fn list_active_by_orchestrator(
        &self,
        orchestrator: &str,
    ) -> LeaseResult<Vec<InstanceLease>> {
        let mut tx = self.begin().await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "{SELECT_LIST_COLUMNS} WHERE orchestrator = ? \
                 AND state NOT IN ('terminated', 'failed'){} ORDER BY lease_id",
                self.org_predicate()
            ),
        );
        let rows = self.bind_org(sqlx::query(&sql).bind(orchestrator)).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter().map(row_to_lease).collect()
    }

    /// List every lease that is NOT in a terminal state (`terminated` /
    /// `failed`), whatever its orchestrator, ordered by `lease_id`. On an
    /// organization-scoped store this is the organization's complete set of
    /// live leases: what organization deletion must see confirmed terminated
    /// before it may count the organization's executors as gone.
    pub async fn list_active(&self) -> LeaseResult<Vec<InstanceLease>> {
        let mut tx = self.begin().await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "{SELECT_LIST_COLUMNS} WHERE state NOT IN ('terminated', 'failed'){} \
                 ORDER BY lease_id",
                self.org_predicate()
            ),
        );
        let rows = self.bind_org(sqlx::query(&sql)).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter().map(row_to_lease).collect()
    }

    /// Whether any lease, in any state (terminal ones included), names
    /// `orchestrator`: whether this store has ever launched on it.
    ///
    /// The reconciler asks this before inventorying an orchestrator that
    /// resolved only to a built-in default endpoint
    /// (`specs/Durable-Execution-State-and-HA.md` §3). Terminal rows count
    /// because a terminal lease does not prove its resource is gone: a
    /// `creating` lease that passes its TTL is marked `failed` while a slow
    /// create can still bring the resource up afterwards, and only an
    /// inventory finds it. An unscoped store answers for every organization;
    /// an organization-scoped store only for its own.
    pub async fn any_for_orchestrator(&self, orchestrator: &str) -> LeaseResult<bool> {
        let mut tx = self.begin().await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "SELECT lease_id FROM instance_leases WHERE orchestrator = ?{} LIMIT 1",
                self.org_predicate()
            ),
        );
        let row = self
            .bind_org(sqlx::query(&sql).bind(orchestrator))
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row.is_some())
    }

    /// Count rows for a lease id (used by tests to prove idempotency — a
    /// repeated `intend()` must not create a second row).
    pub async fn count(&self, lease_id: &str) -> LeaseResult<i64> {
        let mut tx = self.begin().await?;
        let count = self.count_in(&mut tx, lease_id).await?;
        tx.commit().await?;
        Ok(count)
    }

    /// [`Self::get`] inside the operation's transaction.
    async fn get_in(
        &self,
        tx: &mut Transaction<'static, Any>,
        lease_id: &str,
    ) -> LeaseResult<Option<InstanceLease>> {
        let sql = portable_conn(
            tx,
            &format!(
                "{SELECT_LIST_COLUMNS} WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        let row = self
            .bind_org(sqlx::query(&sql).bind(lease_id))
            .fetch_optional(&mut **tx)
            .await?;
        row.as_ref().map(row_to_lease).transpose()
    }

    /// [`Self::count`] inside the operation's transaction.
    async fn count_in(
        &self,
        tx: &mut Transaction<'static, Any>,
        lease_id: &str,
    ) -> LeaseResult<i64> {
        let sql = portable_conn(
            tx,
            &format!(
                "SELECT COUNT(*) AS n FROM instance_leases WHERE lease_id = ?{}",
                self.org_predicate()
            ),
        );
        let row = self.bind_org(sqlx::query(&sql).bind(lease_id)).fetch_one(&mut **tx).await?;
        Ok(row.try_get::<i64, _>("n")?)
    }

    /// Error with [`LeaseError::NotFound`] if no lease row is visible.
    async fn ensure_exists_in(
        &self,
        tx: &mut Transaction<'static, Any>,
        lease_id: &str,
    ) -> LeaseResult<()> {
        if self.count_in(tx, lease_id).await? == 0 {
            return Err(LeaseError::NotFound(lease_id.to_string()));
        }
        Ok(())
    }
}

/// The full lease column list + `FROM`, without any `WHERE` clause, so it
/// backs the single-row [`LeaseStore::get`] and every list query, each of which
/// appends its own predicates.
const SELECT_LIST_COLUMNS: &str = r#"
    SELECT lease_id, org_id, session_id, session_group_id, orchestrator,
           lease_kind, state, desired, cloud_resource_uri, vm_id, executor_id,
           region, team_id, shard_id, last_seen_at, attributes,
           created_at, updated_at, expires_at
      FROM instance_leases
"#;

fn row_to_lease(row: &sqlx::any::AnyRow) -> LeaseResult<InstanceLease> {
    let lease_kind_str: String = row.try_get("lease_kind")?;
    let state_str: String = row.try_get("state")?;
    let desired_str: String = row.try_get("desired")?;
    let lease_kind = LeaseKind::from_str(&lease_kind_str).ok_or_else(|| {
        LeaseError::Db(sqlx::Error::Decode(
            format!("unknown lease_kind {lease_kind_str:?}").into(),
        ))
    })?;
    let state = LeaseState::from_str(&state_str).ok_or_else(|| {
        LeaseError::Db(sqlx::Error::Decode(
            format!("unknown lease state {state_str:?}").into(),
        ))
    })?;
    let desired = DesiredState::from_str(&desired_str).ok_or_else(|| {
        LeaseError::Db(sqlx::Error::Decode(
            format!("unknown desired state {desired_str:?}").into(),
        ))
    })?;
    Ok(InstanceLease {
        lease_id: row.try_get("lease_id")?,
        org_id: row.try_get("org_id")?,
        session_id: row.try_get("session_id")?,
        session_group_id: row.try_get("session_group_id")?,
        orchestrator: row.try_get("orchestrator")?,
        lease_kind,
        state,
        desired,
        cloud_resource_uri: row.try_get("cloud_resource_uri")?,
        vm_id: row.try_get("vm_id")?,
        executor_id: row.try_get("executor_id")?,
        region: row.try_get("region")?,
        team_id: row.try_get("team_id")?,
        shard_id: row.try_get("shard_id")?,
        last_seen_at: row.try_get("last_seen_at")?,
        attributes: row.try_get("attributes")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        expires_at: row.try_get("expires_at")?,
    })
}

/// The default maximum lifetime of a session instance, in seconds: 24 hours
/// (Executor-Enrollment §3.1.1, K2, decision D5). An operator overrides it
/// with the server's `max_session_lifetime_secs` setting
/// (`AH_MAX_SESSION_LIFETIME_SECS`).
pub const DEFAULT_MAX_SESSION_LIFETIME_SECS: u64 = 24 * 60 * 60;

/// The longest maximum session lifetime a deployment may configure, in
/// seconds: 366 days (Executor-Enrollment §3.1.1, K2, decision D5). A larger
/// setting is capped here. A session instance that runs for more than a year
/// is no longer bounded in any useful sense, and a lifetime large enough to
/// put the deadline past the year 9999 would leave a deadline that does not
/// render as an ISO-8601 timestamp, which the reaper cannot read back.
pub const MAX_SESSION_LIFETIME_CEILING_SECS: u64 = 366 * 24 * 60 * 60;

/// Render a Unix time as a lease timestamp: ISO-8601 UTC with milliseconds,
/// the form `created_at` and `db_now` use, so the two compare and parse alike.
pub fn unix_to_lease_timestamp(unix_secs: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix_secs, 0)
        .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// The hard deadline of a `session_instance` lease (Executor-Enrollment
/// §3.1.1, K2, decision D5): its recorded `expires_at`, or, for a lease
/// recorded without one (a launcher that names no deadline, a lease from
/// before the column), its `created_at` plus `max_lifetime_secs`. `None` for
/// a `managed_executor_host` lease, which has no deadline, and for a lease
/// whose timestamps do not parse (logged by the caller, never reaped on a
/// guess).
pub fn session_instance_deadline(
    lease: &InstanceLease,
    max_lifetime_secs: u64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if lease.lease_kind != LeaseKind::SessionInstance {
        return None;
    }
    let parse = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|at| at.with_timezone(&chrono::Utc))
    };
    if let Some(deadline) = lease.expires_at.as_deref() {
        return parse(deadline);
    }
    // Bounded so an absurd configuration cannot overflow the duration (which
    // `chrono::Duration::seconds` refuses with a panic): a century is no
    // deadline anyone means.
    const CENTURY_SECS: i64 = 100 * 365 * 24 * 60 * 60;
    let lifetime = chrono::Duration::seconds(
        i64::try_from(max_lifetime_secs).unwrap_or(CENTURY_SECS).min(CENTURY_SECS),
    );
    parse(&lease.created_at).and_then(|created| created.checked_add_signed(lifetime))
}

/// Host-clock ISO-8601 millisecond UTC timestamp matching the column
/// convention used across the schema (`strftime('%Y-%m-%dT%H:%M:%fZ','now')`).
///
/// NOTE: the [`LeaseStore`] mutators stamp `created_at`/`last_seen_at`/
/// `updated_at` with **database time** ([`crate::db_time::db_now`]) instead, so
/// those columns stay comparable against the reconciler's DB-time TTL checks
/// under replica clock skew (Durable-Execution-State-and-HA §4). This
/// host-clock helper is retained only for the sibling [`crate::quarantine`]
/// store, whose timestamps are not compared against `db_now`.
fn now_iso8601() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Public accessor for the shared ISO-8601 timestamp helper, used by the
/// sibling [`crate::quarantine`] store so quarantine and lease rows carry
/// byte-identical timestamps.
pub fn now_iso8601_pub() -> String {
    now_iso8601()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    fn intend_params(lease_id: &str, kind: LeaseKind) -> IntendParams {
        IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            // Org-level lease by default (NULL team_id). Team-carrying behavior
            // is covered by `intend_records_team_or_null`.
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: kind,
            session_id: Some("sess-1".to_string()),
            session_group_id: None,
            shard_id: Some("org-1:default:0".to_string()),
            region: Some("us-east-1".to_string()),
            attributes: Some(r#"{"instance_type":"m5.large"}"#.to_string()),
            expires_at: None,
        }
    }

    async fn fresh_db() -> Database {
        Database::open_in_memory().await.expect("in-memory db opens")
    }

    /// I1: `intend()` commits a `creating` row before the substrate create is
    /// invoked. We run the launcher sequence on a spawned task and inject a
    /// panic between the committed `intend()` and the (mock) substrate create.
    /// The task unwinds (the simulated crash), and we then prove the
    /// `creating` row survived in the shared database — exactly the
    /// crash-during-create trace the reconciler relies on. The substrate
    /// create's only side effect (recording a `vm_id`) never happened, which
    /// proves the commit landed strictly *before* the create call.
    #[tokio::test]
    async fn lease_intent_committed_before_create() {
        // A file-backed temp DB so the spawned (panicking) task and the
        // post-crash reader open independent pools against the same durable
        // database — modelling "process crashes, reconciler reopens the DB".
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("leases-i1.db");
        let url = format!("sqlite:{}", db_path.display());
        let lease_id = "lease-i1";
        let params = intend_params(lease_id, LeaseKind::SessionInstance);

        // The "doomed process": intend() commits, THEN a panic strikes before
        // the substrate create call. Spawning isolates the unwind so the test
        // process survives to inspect the durable trace.
        let crash_url = url.clone();
        let crash_lease_id = lease_id.to_string();
        let crash = tokio::spawn(async move {
            let db = Database::open(&crash_url, &crate::PoolConfig::default()).await.unwrap();
            let store = LeaseStore::new(db.pool());
            store.intend(&params).await.expect("intend commits");

            // The substrate create — modelled as a step that builds the
            // tagged create request (a reachable use of the lease id, exactly
            // what an adapter does via `lease_tags`) and then crashes the
            // process BEFORE it can run its only durable effect (recording the
            // vm_id). So intend()'s commit is strictly before any create side
            // effect, and the crash leaves the `creating` row as the trace.
            let _create_tags = lease_tags("deploy-test", &crash_lease_id, []);
            // ---- crash point: strictly AFTER intend() committed ----
            panic!("simulated crash at substrate create, after intent commit");
            // The durable effect of create (recording the vm_id) is never
            // reached:
            #[allow(unreachable_code)]
            store
                .record_substrate_id(&crash_lease_id, Some("vm-should-never-exist"), None)
                .await
                .unwrap();
        });
        let joined = crash.await;
        assert!(
            joined.is_err(),
            "the simulated crash must have unwound the task"
        );

        // A fresh process/pool reopens the same DB: the committed `creating`
        // row survives the crash.
        let db = Database::open(&url, &crate::PoolConfig::default()).await.unwrap();
        let store = LeaseStore::new(db.pool());
        let lease = store.get(lease_id).await.unwrap().expect("creating row survives the crash");
        assert_eq!(
            lease.state,
            LeaseState::Creating,
            "row is durably `creating`"
        );
        assert_eq!(lease.desired, DesiredState::Running);
        // The substrate id was never recorded because create never ran.
        assert!(
            lease.vm_id.is_none(),
            "create never ran, so no vm_id was recorded"
        );
    }

    /// `any_for_orchestrator` answers "has this store ever launched on the
    /// orchestrator": false with no row, true for a live lease, and still
    /// true once that lease is terminal (a `failed` create may yet have left
    /// a resource behind), and only for the orchestrator the lease names.
    #[tokio::test]
    async fn any_for_orchestrator_counts_leases_in_every_state() {
        let db = fresh_db().await;
        let store = LeaseStore::new(db.pool());
        assert!(!store.any_for_orchestrator("aws-ec2").await.unwrap());

        store
            .intend(&intend_params("lease-any", LeaseKind::SessionInstance))
            .await
            .unwrap();
        assert!(store.any_for_orchestrator("aws-ec2").await.unwrap());
        assert!(!store.any_for_orchestrator("nomad-job").await.unwrap());

        store.mark_failed("lease-any").await.unwrap();
        assert!(
            store.list_active_by_orchestrator("aws-ec2").await.unwrap().is_empty(),
            "the lease is terminal"
        );
        assert!(
            store.any_for_orchestrator("aws-ec2").await.unwrap(),
            "a terminal lease still counts"
        );
    }

    /// I3: `mark_terminated()` refuses (and rolls back / mutates nothing)
    /// unless the substrate confirms the resource is gone.
    #[tokio::test]
    async fn lease_terminal_only_after_confirmed_gone() {
        let db = fresh_db().await;
        let store = LeaseStore::new(db.pool());
        let lease_id = "lease-i3";

        store
            .intend(&intend_params(lease_id, LeaseKind::SessionInstance))
            .await
            .unwrap();
        store.mark_running(lease_id, Some("exec-1")).await.unwrap();
        store.mark_desired_terminated(lease_id).await.unwrap();

        // Substrate has NOT yet confirmed gone -> must be refused, no mutation.
        let err = store
            .mark_terminated(lease_id, false)
            .await
            .expect_err("must refuse to go terminal without confirmation");
        assert!(matches!(err, LeaseError::NotConfirmedGone { .. }));

        let lease = store.get(lease_id).await.unwrap().unwrap();
        assert_ne!(
            lease.state,
            LeaseState::Terminated,
            "state must NOT be terminal while the resource is unconfirmed"
        );
        assert_eq!(
            lease.state,
            LeaseState::Running,
            "state is untouched by the refused call"
        );

        // Now the substrate confirms gone -> the transition is allowed.
        store.mark_terminated(lease_id, true).await.unwrap();
        let lease = store.get(lease_id).await.unwrap().unwrap();
        assert_eq!(
            lease.state,
            LeaseState::Terminated,
            "terminal only after confirmed gone"
        );
    }

    /// Idempotency: repeating intend()/mark_* with the same lease_id is a
    /// no-op, not a duplicate.
    #[tokio::test]
    async fn lease_ops_idempotent_on_lease_id() {
        let db = fresh_db().await;
        let store = LeaseStore::new(db.pool());
        let lease_id = "lease-idem";
        let params = intend_params(lease_id, LeaseKind::SessionInstance);

        // intend() twice -> exactly one row.
        store.intend(&params).await.unwrap();
        store.intend(&params).await.unwrap();
        assert_eq!(
            store.count(lease_id).await.unwrap(),
            1,
            "intend is idempotent (one row)"
        );
        let after_first = store.get(lease_id).await.unwrap().unwrap();
        assert_eq!(after_first.state, LeaseState::Creating);

        // record_substrate_id twice -> same identity, still one row.
        store
            .record_substrate_id(lease_id, Some("vm-1"), Some("arn:vm-1"))
            .await
            .unwrap();
        store
            .record_substrate_id(lease_id, Some("vm-1"), Some("arn:vm-1"))
            .await
            .unwrap();
        assert_eq!(store.count(lease_id).await.unwrap(), 1);
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().vm_id.as_deref(),
            Some("vm-1")
        );

        // mark_running twice -> still running, one row.
        store.mark_running(lease_id, Some("exec-1")).await.unwrap();
        store.mark_running(lease_id, Some("exec-1")).await.unwrap();
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().state,
            LeaseState::Running
        );

        // mark_desired_terminated twice -> idempotent.
        store.mark_desired_terminated(lease_id).await.unwrap();
        store.mark_desired_terminated(lease_id).await.unwrap();
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().desired,
            DesiredState::Terminated
        );

        // mark_terminated (confirmed) twice -> idempotent terminal, one row.
        store.mark_terminated(lease_id, true).await.unwrap();
        store.mark_terminated(lease_id, true).await.unwrap();
        assert_eq!(
            store.count(lease_id).await.unwrap(),
            1,
            "no duplicate after repeated terminal"
        );
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().state,
            LeaseState::Terminated
        );
    }

    /// §2: the store rejects `desired=stopped` for a `session_instance` lease;
    /// a `managed_executor_host` lease accepts it.
    #[tokio::test]
    async fn lease_store_rejects_stop_for_session_instance() {
        let db = fresh_db().await;
        let store = LeaseStore::new(db.pool());

        // session_instance: stop is invalid.
        let sess = "lease-sess";
        store.intend(&intend_params(sess, LeaseKind::SessionInstance)).await.unwrap();
        let err = store
            .mark_desired_stopped(sess)
            .await
            .expect_err("session_instance must reject desired=stopped");
        assert!(matches!(err, LeaseError::StopNotSupported { .. }));
        // Untouched.
        assert_eq!(
            store.get(sess).await.unwrap().unwrap().desired,
            DesiredState::Running
        );

        // managed_executor_host: stop is allowed.
        let host = "lease-host";
        store
            .intend(&intend_params(host, LeaseKind::ManagedExecutorHost))
            .await
            .unwrap();
        store.mark_desired_stopped(host).await.expect("host accepts desired=stopped");
        assert_eq!(
            store.get(host).await.unwrap().unwrap().desired,
            DesiredState::Stopped
        );
    }

    /// A context provider for the organization-scoped store on SQLite, where
    /// there is no row-level security to prove an organization to: the scope
    /// then rests on the `org_id` predicate every scoped statement carries.
    #[derive(Debug)]
    struct UnprovenSqliteContext;

    #[async_trait::async_trait]
    impl TenantTransactionContext for UnprovenSqliteContext {
        async fn establish(
            &self,
            _tx: &mut Transaction<'_, Any>,
            _org_id: &str,
        ) -> std::result::Result<(), sqlx::Error> {
            Ok(())
        }
    }

    fn host_params(lease_id: &str, org_id: &str) -> IntendParams {
        IntendParams {
            org_id: org_id.to_string(),
            ..intend_params(lease_id, LeaseKind::ManagedExecutorHost)
        }
    }

    /// An organization-scoped store reads, renews, retargets and terminates
    /// only its own organization's leases: another organization's lease is
    /// indistinguishable from a missing one (`None` / `NotFound`), never a
    /// silent success, and an intent can neither name another organization
    /// nor adopt a lease id another organization already holds.
    #[tokio::test]
    async fn org_scoped_store_is_confined_to_its_organization() {
        let db = fresh_db().await;
        let context = UnprovenSqliteContext;
        let org_a = LeaseStore::for_org(db.pool(), &context, "org-a");
        let org_b = LeaseStore::for_org(db.pool(), &context, "org-b");
        assert_eq!(org_a.org_id(), Some("org-a"));
        assert_eq!(LeaseStore::new(db.pool()).org_id(), None);

        org_a.intend(&host_params("lease-a", "org-a")).await.unwrap();

        // Org B sees nothing of org A's lease and cannot act on it.
        assert!(org_b.get("lease-a").await.unwrap().is_none());
        assert_eq!(org_b.count("lease-a").await.unwrap(), 0);
        assert!(org_b.list_active().await.unwrap().is_empty());
        assert!(org_b.list_active_by_orchestrator("aws-ec2").await.unwrap().is_empty());
        for refused in [
            org_b.record_substrate_id("lease-a", Some("vm-x"), None).await,
            org_b.mark_running("lease-a", None).await,
            org_b.mark_desired_terminated("lease-a").await,
            org_b.mark_desired_stopped("lease-a").await,
            org_b.mark_desired_running("lease-a").await,
            org_b.mark_terminated("lease-a", true).await,
            org_b.mark_terminated("lease-a", false).await,
            org_b.mark_failed("lease-a").await,
            org_b.mark_stopping("lease-a").await,
            org_b.mark_stopped("lease-a").await,
            org_b.set_last_seen("lease-a").await,
            org_b.set_created_at_for_test("lease-a", -60).await,
        ] {
            assert!(
                matches!(refused, Err(LeaseError::NotFound(ref id)) if id == "lease-a"),
                "org B must get NotFound for org A's lease, got {refused:?}"
            );
        }

        // Org B can neither adopt org A's lease id nor intend for org A.
        let adopted = org_b.intend(&host_params("lease-a", "org-b")).await;
        assert!(
            matches!(adopted, Err(LeaseError::TenantContext(_))),
            "an intent on a lease id another org holds must be refused, got {adopted:?}"
        );
        let forged = org_b.intend(&host_params("lease-forged", "org-a")).await;
        assert!(
            matches!(forged, Err(LeaseError::TenantContext(_))),
            "an intent naming another org must be refused, got {forged:?}"
        );
        let unscoped = LeaseStore::new(db.pool());
        assert_eq!(unscoped.count("lease-forged").await.unwrap(), 0);

        // Org A's lease is untouched by all of the above.
        let lease = unscoped.get("lease-a").await.unwrap().unwrap();
        assert_eq!(
            (
                lease.org_id.as_str(),
                lease.state,
                lease.desired,
                lease.vm_id
            ),
            ("org-a", LeaseState::Creating, DesiredState::Running, None)
        );

        // Org A drives its own lease through the whole host lifecycle.
        org_a
            .record_substrate_id("lease-a", Some("vm-a"), Some("arn:vm-a"))
            .await
            .unwrap();
        org_a.mark_running("lease-a", Some("exec-a")).await.unwrap();
        org_a.set_last_seen("lease-a").await.unwrap();
        org_a.mark_desired_stopped("lease-a").await.unwrap();
        org_a.mark_stopped("lease-a").await.unwrap();
        org_a.mark_desired_running("lease-a").await.unwrap();
        org_a.mark_running("lease-a", None).await.unwrap();
        assert_eq!(org_a.list_active().await.unwrap().len(), 1);
        org_a.mark_desired_terminated("lease-a").await.unwrap();
        assert!(matches!(
            org_a.mark_terminated("lease-a", false).await,
            Err(LeaseError::NotConfirmedGone { .. })
        ));
        org_a.mark_terminated("lease-a", true).await.unwrap();
        let lease = org_a.get("lease-a").await.unwrap().unwrap();
        assert_eq!(
            (lease.state, lease.desired, lease.vm_id.as_deref()),
            (
                LeaseState::Terminated,
                DesiredState::Terminated,
                Some("vm-a")
            )
        );
        assert!(org_a.list_active().await.unwrap().is_empty());
    }

    /// `withdraw_unprovisioned` claims a lease id only when no lease of any
    /// organization holds it, and the terminal row it writes survives a late
    /// `intend` for the same id (the intent is an idempotent no-op on it), so
    /// a provisioner that checks the lease after its intent sees it withdrawn.
    #[tokio::test]
    async fn withdraw_unprovisioned_claims_only_an_unheld_lease_id() {
        let db = fresh_db().await;
        let context = UnprovenSqliteContext;
        let org_a = LeaseStore::for_org(db.pool(), &context, "org-a");
        let org_b = LeaseStore::for_org(db.pool(), &context, "org-b");
        let unscoped = LeaseStore::new(db.pool());

        // An id no lease holds is claimed, as a terminal row of the store's org.
        assert!(org_a.withdraw_unprovisioned(&host_params("lease-free", "org-a")).await.unwrap());
        let lease = unscoped.get("lease-free").await.unwrap().unwrap();
        assert_eq!(
            (
                lease.org_id.as_str(),
                lease.state,
                lease.desired,
                lease.vm_id
            ),
            (
                "org-a",
                LeaseState::Terminated,
                DesiredState::Terminated,
                None
            )
        );
        assert!(org_a.list_active().await.unwrap().is_empty());

        // A second claim, by the same or another org, finds the id held.
        assert!(!org_a.withdraw_unprovisioned(&host_params("lease-free", "org-a")).await.unwrap());
        assert!(!org_b.withdraw_unprovisioned(&host_params("lease-free", "org-b")).await.unwrap());

        // A late intent for the withdrawn id leaves the terminal row in place.
        org_a.intend(&host_params("lease-free", "org-a")).await.unwrap();
        let lease = unscoped.get("lease-free").await.unwrap().unwrap();
        assert_eq!(
            (lease.state, lease.desired),
            (LeaseState::Terminated, DesiredState::Terminated)
        );

        // An id another organization holds (hidden from this store) is never
        // claimed, and that lease is left untouched.
        org_b.intend(&host_params("lease-b", "org-b")).await.unwrap();
        assert!(!org_a.withdraw_unprovisioned(&host_params("lease-b", "org-a")).await.unwrap());
        let lease = unscoped.get("lease-b").await.unwrap().unwrap();
        assert_eq!(
            (lease.org_id.as_str(), lease.state, lease.desired),
            ("org-b", LeaseState::Creating, DesiredState::Running)
        );

        // A withdrawal naming another organization is refused outright.
        let forged = org_a.withdraw_unprovisioned(&host_params("lease-x", "org-b")).await;
        assert!(
            matches!(forged, Err(LeaseError::TenantContext(_))),
            "a withdrawal naming another org must be refused, got {forged:?}"
        );
        assert_eq!(unscoped.count("lease-x").await.unwrap(), 0);
    }

    /// I2: the shared tag-stamping helper produces the lease_id +
    /// ah-owner=<deployment-id> tags every adapter stamps into the create
    /// request.
    #[test]
    fn lease_tags_carry_owner_and_lease_id() {
        let tags = lease_tags(
            "deploy-xyz",
            "lease-abc",
            [("custom".to_string(), "v".to_string())],
        );
        assert_eq!(
            tags.get(AH_OWNER_TAG).map(String::as_str),
            Some("deploy-xyz")
        );
        assert_eq!(
            tags.get(AH_LEASE_TAG).map(String::as_str),
            Some("lease-abc")
        );
        assert_eq!(tags.get("custom").map(String::as_str), Some("v"));

        let owner = owner_tags("deploy-xyz");
        assert_eq!(owner.len(), 1);
        assert_eq!(
            owner.get(AH_OWNER_TAG).map(String::as_str),
            Some("deploy-xyz")
        );
    }

    /// §4 DB-time discipline: `intend()` stamps `created_at` in **database
    /// time** ([`crate::db_time::db_now`]), not the host clock, so the
    /// reconciler's create-TTL check (which compares `created_at` against a
    /// DB-time cutoff) cannot prematurely reap a fresh `creating` lease under
    /// host/replica clock skew.
    ///
    /// We simulate the reconciler check directly: a fresh `creating` lease is
    /// compared against the DB-time create-TTL cutoff `db_now - ttl`. Because
    /// `created_at` was stamped in DB time, it is strictly newer than the
    /// cutoff and the lease is NOT past-TTL — regardless of any skew between the
    /// host clock and DB time (mirrors the M4 `lease_expiry_uses_db_time_not_
    /// host_clock` pattern). A back-dated `created_at` (DB-time) is correctly
    /// detected as past-TTL, proving the comparison is sound.
    #[tokio::test]
    async fn create_ttl_uses_db_time_not_host_clock() {
        let db = fresh_db().await;
        let store = LeaseStore::new(db.pool());
        let lease_id = "lease-ttl-skew";
        store
            .intend(&intend_params(lease_id, LeaseKind::SessionInstance))
            .await
            .unwrap();

        let created_at = store.get(lease_id).await.unwrap().unwrap().created_at;

        // The reconciler's create-TTL cutoff in DB time: a lease is past-TTL
        // when `created_at < db_now - create_ttl`. Compute it ON THE DATABASE so
        // the comparison is host-clock independent.
        let create_ttl_secs = 300;
        let cutoff = crate::db_time::db_now_plus(db.pool(), -create_ttl_secs).await.unwrap();
        // A freshly-stamped (DB-time) `created_at` is newer than the cutoff, so
        // the lease is NOT past-TTL — even if the host wall clock is skewed.
        assert!(
            created_at >= cutoff,
            "a fresh DB-time `created_at` ({created_at}) must NOT be past the DB-time create-TTL cutoff ({cutoff})"
        );

        // Now back-date the lease in DB time well past the TTL: the SAME DB-time
        // comparison correctly flags it as past-TTL (the check itself is sound).
        store.set_created_at_for_test(lease_id, -(create_ttl_secs + 60)).await.unwrap();
        let aged = store.get(lease_id).await.unwrap().unwrap().created_at;
        let cutoff2 = crate::db_time::db_now_plus(db.pool(), -create_ttl_secs).await.unwrap();
        assert!(
            aged < cutoff2,
            "a back-dated (DB-time) `created_at` ({aged}) is correctly past the create-TTL cutoff ({cutoff2})"
        );
    }
}
