// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local resource-intent ledger — Task-Resource-Management M1 (R1/R2
//! write-ahead).
//!
//! This is the durable local realization of R1 and R2 from
//! [`specs/Task-Resource-Management.md`] §2:
//!
//! - **R1 — persist intent before allocation (write-ahead).** The branch
//!   (ownership root) and a per-resource **intent** row (`state=creating`, the
//!   planned name, the idempotency token, the owning branch id) are committed to
//!   durable storage **before** any provider create call is issued. A crash
//!   during creation therefore always leaves a durable `creating` row to
//!   reconcile from. [`ResourceIntentStore::provision`] structurally enforces
//!   this ordering: it commits the intent, *then* runs the caller-supplied
//!   create side effect, *then* records the resolved identity.
//! - **R2 — record the association as soon as it is known, idempotently.** The
//!   moment the create call returns an identity it is written back to the intent
//!   row ([`ResourceIntentStore::record_identity`]). Create is **idempotent**,
//!   keyed by the intent's stable idempotency token, so a retry after an
//!   uncertain outcome never double-allocates. A resource reaches `terminated`
//!   **only** after the caller confirms it is gone
//!   ([`ResourceIntentStore::mark_terminated`]'s `confirm_gone` evidence),
//!   never optimistically.
//!
//! Ownership is a tree `branch -> {resource, ...}`. The branch row is the root
//! and must exist before its first resource intent (branch-before-resource);
//! [`ResourceIntentStore::commit_intent`] enforces this explicitly (SQLite does
//! not enforce foreign keys at runtime in this deployment) in addition to the
//! schema-level `FOREIGN KEY`.
//!
//! The provider trait and the reconciler/reaper that drive this ledger are
//! built in M2/M3; this module is only the ledger, its write-ahead API, and the
//! migration.

use sqlx::{Any, AnyPool, Row, Transaction};

use crate::Database;
use crate::db_time::{conn_is_postgres, db_now, db_now_conn};
use crate::dialect::{portable, portable_conn};
use crate::tenant::TenantContext;
use crate::{Error, Result};

/// The provider that owns a class of resource on one substrate.
///
/// Stored as a stable lowercase tag; unknown tags read back from the database
/// are surfaced as an error rather than silently remapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceProvider {
    /// AgentHarborFS on macOS FSKit (disk-image attachments, livefsd mount
    /// registrations, `fskitd` pins).
    AgentHarborFsFskit,
    /// ZFS / Btrfs snapshots and clones.
    Zfs,
    /// AgentHarborFS over FUSE.
    AgentHarborFsFuse,
    /// A logical AgentHarborFS branch (`<mount>/branches/<id>`), created over the
    /// control transport. This is a **distinct** bucket from the FSKit/FUSE
    /// substrate providers on purpose (Task-Resource-Management M16): a logical
    /// branch has its own control-protocol inventory
    /// ([`AgentHarborFsBranchProvider`](../../ah_fs_snapshots/resource_provider/agentharborfs_branch/struct.AgentHarborFsBranchProvider.html)),
    /// so its obligation must never be scoped to (and falsely discharged by) the
    /// path-based FSKit/FUSE inventory that cannot see it.
    AgentHarborFsBranch,
    /// A devcontainer runtime.
    Devcontainer,
    /// A cloud VM / instance adapter.
    Cloud,
}

impl ResourceProvider {
    /// Return the stable database tag for this provider.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::AgentHarborFsFskit => "agentharborfs-fskit",
            Self::Zfs => "zfs",
            Self::AgentHarborFsFuse => "agentharborfs-fuse",
            Self::AgentHarborFsBranch => "agentharborfs-branch",
            Self::Devcontainer => "devcontainer",
            Self::Cloud => "cloud",
        }
    }

    fn from_db_str(value: &str) -> Result<Self> {
        match value {
            "agentharborfs-fskit" => Ok(Self::AgentHarborFsFskit),
            "zfs" => Ok(Self::Zfs),
            "agentharborfs-fuse" => Ok(Self::AgentHarborFsFuse),
            "agentharborfs-branch" => Ok(Self::AgentHarborFsBranch),
            "devcontainer" => Ok(Self::Devcontainer),
            "cloud" => Ok(Self::Cloud),
            other => Err(Error::generic(format!(
                "unknown resource provider '{other}'"
            ))),
        }
    }
}

/// The lifecycle state of a resource intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIntentState {
    /// Intent committed (write-ahead); the provider create call has not yet
    /// confirmed an identity.
    Creating,
    /// The resource exists and its identity has been recorded (R2 write-back).
    Running,
    /// Deletion has been requested but the resource is not yet confirmed gone.
    Terminating,
    /// The provider confirmed the resource is gone (confirm-before-terminal).
    Terminated,
    /// Creation failed; the intent may be released for retry.
    Failed,
}

impl ResourceIntentState {
    /// Return the stable database tag for this state.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Running => "running",
            Self::Terminating => "terminating",
            Self::Terminated => "terminated",
            Self::Failed => "failed",
        }
    }

    fn from_db_str(value: &str) -> Result<Self> {
        match value {
            "creating" => Ok(Self::Creating),
            "running" => Ok(Self::Running),
            "terminating" => Ok(Self::Terminating),
            "terminated" => Ok(Self::Terminated),
            "failed" => Ok(Self::Failed),
            other => Err(Error::generic(format!(
                "unknown resource intent state '{other}'"
            ))),
        }
    }
}

/// The prefix a `resource_kind` carries when its resource outlives the process
/// that allocated it. A persistent resource is reclaimed only by an explicit
/// removal request, never by owner death or lease expiry — see
/// `ah_fs_snapshots::reconciler::decide_zfs_intent_lease`, which reads exactly
/// this distinction, and
/// [`promote_intent_to_persistent`](ResourceIntentStore::promote_intent_to_persistent),
/// which is how a session-owned intent acquires it after the fact.
pub const PERSISTENT_RESOURCE_KIND_PREFIX: &str = "persistent-";

/// The plan for a single resource, chosen **before** creation so R1's intent
/// row is complete (name/token planned up front).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceIntentPlan {
    /// The owning branch (ownership root). Must already be committed via
    /// [`ResourceIntentStore::ensure_branch`].
    pub branch_id: String,
    /// The provider that will create the resource.
    pub provider: ResourceProvider,
    /// The substrate resource kind (e.g. `clone`, `snapshot`, `mount`).
    pub resource_kind: String,
    /// The planned name/path, chosen before the create call.
    pub planned_name: String,
    /// The stable per-resource idempotency token.
    pub idempotency_token: String,
}

/// One durable resource-intent row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceIntent {
    /// Unique intent id (UUID).
    pub id: String,
    /// The owning branch id.
    pub branch_id: String,
    /// The provider that owns the resource.
    pub provider: ResourceProvider,
    /// The substrate resource kind.
    pub resource_kind: String,
    /// The planned name/path.
    pub planned_name: String,
    /// The stable per-resource idempotency token.
    pub idempotency_token: String,
    /// The current lifecycle state.
    pub state: ResourceIntentState,
    /// The resolved substrate identity, once known (R2 write-back); `None`
    /// while `state == Creating` and the create call has not yet returned.
    pub resource_identity: Option<String>,
    /// RFC-3339 UTC timestamp the intent was committed (before allocation).
    pub created_at: String,
    /// RFC-3339 UTC timestamp of the most recent state update.
    pub last_seen: String,
}

impl ResourceIntent {
    /// Whether the resource identity has been recorded (R2 write-back done).
    pub fn has_identity(&self) -> bool {
        self.resource_identity.is_some()
    }
}

/// The local resource-intent ledger store.
///
/// Operates over an [`AnyPool`] (SQLite locally, PostgreSQL in the HA fleet)
/// exactly like the other durable stores in this crate.
#[derive(Clone)]
pub struct ResourceIntentStore {
    pool: AnyPool,
    /// The branch this store is creating and its genesis parent, which
    /// [`Self::ensure_branch`] of that branch commits with its ownership
    /// root ([`Self::with_branch_parent`]).
    genesis: Option<(String, String)>,
}

impl ResourceIntentStore {
    /// Create a new store over the given pool.
    pub fn new(pool: &AnyPool) -> Self {
        Self {
            pool: pool.clone(),
            genesis: None,
        }
    }

    /// This store creates branch `branch_id`, whose genesis parent is
    /// `parent` (WA3b D1): the parent is committed with the branch's
    /// ownership root, in the same statement, before any resource of the
    /// branch is allocated (`specs/CLI/snapshot.md` § `ah branch create`,
    /// "Parent"). The provider that commits the root is the one that knows
    /// it needs a ledger obligation, so a branch whose provider has none (a
    /// git worktree, a Btrfs subvolume) gets no ledger row from this, and
    /// stays reclaimable through its cleanup token.
    pub fn with_branch_parent(mut self, branch_id: &str, parent: &str) -> Self {
        self.genesis = Some((branch_id.to_string(), parent.to_string()));
        self
    }

    /// Commit the branch (ownership root) row if it does not already exist.
    ///
    /// This is idempotent, and MUST be called before the branch's first
    /// resource intent (branch-before-resource). Re-calling it for an existing
    /// branch refreshes `last_seen` without disturbing `created_at`.
    ///
    /// This is the deployment-level (local daemon and CLI) view: a branch it
    /// commits has no owning organization (`owner_org_id` stays NULL), and it
    /// never changes the owner of an existing row. Hosted request paths use
    /// [`TenantResourceIntentStore::ensure_branch`], which stamps the owner.
    ///
    /// For the branch named by [`Self::with_branch_parent`] it also records
    /// the genesis parent, unless the row already has one: parentage is
    /// recorded once and never changes.
    pub async fn ensure_branch(&self, branch_id: &str) -> Result<()> {
        let now = db_now(&self.pool).await?;
        let parent = self
            .genesis
            .as_ref()
            .filter(|(branch, _)| branch == branch_id)
            .map(|(_, parent)| parent.as_str());
        let sql = portable(
            &self.pool,
            r#"
            INSERT INTO resource_branches (id, created_at, last_seen, parent_branch_id)
            VALUES (?, ?, ?, ?)
            ON CONFLICT (id) DO UPDATE SET
                last_seen = excluded.last_seen,
                parent_branch_id = COALESCE(
                    resource_branches.parent_branch_id,
                    excluded.parent_branch_id
                )
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(branch_id)
            .bind(&now)
            .bind(&now)
            .bind(parent)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The genesis parent recorded for the ledger branch `branch_id`.
    pub async fn branch_parent(&self, branch_id: &str) -> Result<Option<String>> {
        let sql = portable(
            &self.pool,
            "SELECT parent_branch_id FROM resource_branches WHERE id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(branch_id).fetch_optional(&self.pool).await?;
        Ok(match row {
            Some(row) => row.try_get::<Option<String>, _>("parent_branch_id")?,
            None => None,
        })
    }

    /// Refresh an owning branch only while one exact intent remains active.
    ///
    /// This and [`mark_terminating_if_owner_unchanged`](Self::mark_terminating_if_owner_unchanged)
    /// serialize on the branch row in one transaction. Therefore heartbeat and
    /// teardown have a total order: a winning heartbeat changes the observed
    /// version and fences teardown, while a winning teardown makes heartbeat
    /// return `false` without refreshing ownership.
    pub async fn heartbeat_branch_if_intent_active(
        &self,
        intent_id: &str,
        branch_id: &str,
    ) -> Result<bool> {
        let lock_sql = portable(
            &self.pool,
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = ?",
        )
        .await?;
        let active_sql = portable(
            &self.pool,
            r#"
            SELECT 1 FROM resource_intents
            WHERE id = ? AND branch_id = ? AND state IN ('creating', 'running')
            LIMIT 1
            "#,
        )
        .await?;
        let read_sql = portable(
            &self.pool,
            "SELECT last_seen FROM resource_branches WHERE id = ?",
        )
        .await?;
        let update_sql = portable(
            &self.pool,
            "UPDATE resource_branches SET last_seen = ? WHERE id = ?",
        )
        .await?;

        let mut tx = self.pool.begin().await?;
        if sqlx::query(&lock_sql).bind(branch_id).execute(&mut *tx).await?.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(false);
        }
        if sqlx::query(&active_sql)
            .bind(intent_id)
            .bind(branch_id)
            .fetch_optional(&mut *tx)
            .await?
            .is_none()
        {
            tx.rollback().await?;
            return Ok(false);
        }
        let current = sqlx::query(&read_sql)
            .bind(branch_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get::<String, _>("last_seen")?;
        let now = db_now_conn(&mut tx).await?;
        let next = monotonic_heartbeat_timestamp(&current, &now)?;
        sqlx::query(&update_sql).bind(next).bind(branch_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Run an idempotent substrate renewal only while an exact intent remains
    /// allocating or running under an owner heartbeat no older than the version
    /// the caller observed.
    ///
    /// The durable state is checked both before and after `renew`. No database
    /// transaction or row lock is held across the external operation: a
    /// concurrent termination may proceed, and the post-operation check then
    /// reports that renewal authority was lost. Exact provider branch/token
    /// authority makes such a late renewal harmless and prevents it from
    /// touching a replacement resource.
    pub async fn renew_if_intent_active_fenced<T, F, Fut>(
        &self,
        intent_id: &str,
        branch_id: &str,
        observed_branch_last_seen: &str,
        renew: F,
    ) -> Result<Option<T>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let authority_sql = portable(
            &self.pool,
            r#"
            SELECT resource_branches.last_seen
            FROM resource_intents
            JOIN resource_branches ON resource_branches.id = resource_intents.branch_id
            WHERE resource_intents.id = ?
              AND resource_intents.branch_id = ?
              AND resource_intents.state IN ('creating', 'running')
            LIMIT 1
            "#,
        )
        .await?;
        let authority_is_active = |row: Option<sqlx::any::AnyRow>| -> Result<bool> {
            let Some(row) = row else {
                return Ok(false);
            };
            let current = row.try_get::<String, _>("last_seen")?;
            Ok(!heartbeat_timestamp_is_older(
                &current,
                observed_branch_last_seen,
            )?)
        };

        let before = sqlx::query(&authority_sql)
            .bind(intent_id)
            .bind(branch_id)
            .fetch_optional(&self.pool)
            .await?;
        if !authority_is_active(before)? {
            return Ok(None);
        }

        let renewed = renew().await?;

        let after = sqlx::query(&authority_sql)
            .bind(intent_id)
            .bind(branch_id)
            .fetch_optional(&self.pool)
            .await?;
        if !authority_is_active(after)? {
            return Ok(None);
        }
        Ok(Some(renewed))
    }

    /// Whether the branch (ownership root) has been committed.
    pub async fn branch_exists(&self, branch_id: &str) -> Result<bool> {
        let sql = portable(
            &self.pool,
            "SELECT 1 FROM resource_branches WHERE id = ? LIMIT 1",
        )
        .await?;
        Ok(sqlx::query(&sql).bind(branch_id).fetch_optional(&self.pool).await?.is_some())
    }

    /// Bump a branch's last-activity timestamp because a user just did
    /// something with it — entering it, or running a command in it
    /// (`Task-Resource-Management.md` §6: an exec *is* activity, and an
    /// actively used branch must not be flagged abandoned and reaped).
    ///
    /// UPDATE-only on purpose: it returns `false` for a branch the ledger does
    /// not hold rather than inserting one. Every path that *creates* an
    /// ownership root does so with [`ensure_branch`](Self::ensure_branch) before
    /// recording an obligation; a heartbeat that could conjure a branch would
    /// create a root with no intents, which the abandonment listing would then
    /// report forever as a branch owning nothing.
    ///
    /// Unlike [`heartbeat_branch_if_intent_active`](Self::heartbeat_branch_if_intent_active)
    /// this is not fenced on an intent, because it reports *user* activity on a
    /// persistent branch rather than an owner process's liveness.
    pub async fn touch_branch_activity(&self, branch_id: &str) -> Result<bool> {
        let read_sql = portable(
            &self.pool,
            "SELECT last_seen FROM resource_branches WHERE id = ?",
        )
        .await?;
        let update_sql = portable(
            &self.pool,
            "UPDATE resource_branches SET last_seen = ? WHERE id = ?",
        )
        .await?;

        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query(&read_sql).bind(branch_id).fetch_optional(&mut *tx).await?
        else {
            tx.rollback().await?;
            return Ok(false);
        };
        let current = row.try_get::<String, _>("last_seen")?;
        let now = db_now_conn(&mut tx).await?;
        // Monotonic, like every other heartbeat writer: a clock that steps back
        // must not make a branch look idler than it already was.
        let next = monotonic_heartbeat_timestamp(&current, &now)?;
        sqlx::query(&update_sql).bind(next).bind(branch_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// **R1: persist intent before allocation.** Commit a `creating`-state
    /// intent row for `plan`, keyed idempotently by its idempotency token,
    /// **before** any provider create side effect runs.
    ///
    /// - Idempotent: re-issuing with a token already present returns the
    ///   existing row unchanged (no second intent, no double-allocation).
    /// - Branch-before-resource: fails if `plan.branch_id` has not been
    ///   committed via [`ensure_branch`](Self::ensure_branch).
    pub async fn commit_intent(&self, plan: &ResourceIntentPlan) -> Result<ResourceIntent> {
        // Branch-before-resource: enforce the ownership root exists. SQLite does
        // not enforce the FK at runtime in this deployment, so we check here in
        // addition to the schema-level FOREIGN KEY.
        if !self.branch_exists(&plan.branch_id).await? {
            return Err(Error::generic(format!(
                "cannot commit resource intent: owning branch '{}' does not exist \
                 (branch must be committed before its first resource intent)",
                plan.branch_id
            )));
        }

        let id = uuid::Uuid::new_v4().to_string();
        let now = db_now(&self.pool).await?;
        // Idempotent by token: a re-issue with the same token is a no-op insert,
        // so no second intent row is ever created.
        let insert = portable(
            &self.pool,
            r#"
            INSERT INTO resource_intents (
                id, branch_id, provider, resource_kind, planned_name,
                idempotency_token, state, resource_identity, created_at, last_seen
            )
            VALUES (?, ?, ?, ?, ?, ?, 'creating', NULL, ?, ?)
            ON CONFLICT (idempotency_token) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&insert)
            .bind(&id)
            .bind(&plan.branch_id)
            .bind(plan.provider.as_db_str())
            .bind(&plan.resource_kind)
            .bind(&plan.planned_name)
            .bind(&plan.idempotency_token)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await?;

        // Return whichever row now owns the token (freshly inserted, or the
        // pre-existing one on an idempotent re-issue).
        let intent = self
            .get_by_token(&plan.idempotency_token)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after commit"))?;
        if intent.branch_id != plan.branch_id
            || intent.provider != plan.provider
            || intent.resource_kind != plan.resource_kind
            || intent.planned_name != plan.planned_name
        {
            return Err(Error::generic(format!(
                "idempotency token '{}' is already bound to a different resource plan",
                plan.idempotency_token
            )));
        }
        Ok(intent)
    }

    /// **R2: record the association as soon as it is known.** Write the resolved
    /// substrate identity back to the intent row and advance it to `running`.
    pub async fn record_identity(&self, intent_id: &str, identity: &str) -> Result<ResourceIntent> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            r#"
            UPDATE resource_intents
            SET resource_identity = ?, state = 'running', last_seen = ?
            WHERE id = ?
              AND state IN ('creating', 'running', 'failed')
              AND (resource_identity IS NULL OR resource_identity = ?)
            "#,
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(identity)
            .bind(&now)
            .bind(intent_id)
            .bind(identity)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::generic(format!(
                "cannot record identity for '{intent_id}': intent is missing, terminating, terminal, or bound to another identity"
            )));
        }
        self.get(intent_id)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after record_identity"))
    }

    /// The full **plan -> commit-intent -> create -> record-identity** helper a
    /// provider calls.
    ///
    /// This is the structural enforcement of R1: the intent is committed
    /// (durably, `state=creating`) **before** `create` runs, so a crash inside
    /// `create` leaves the durable `creating` row behind. `create` receives the
    /// committed intent and returns the resolved substrate identity, which is
    /// then written back (R2).
    ///
    /// **Idempotent by token:** if an intent for this token already carries a
    /// recorded identity (a prior `provision` completed), `create` is **not**
    /// invoked again and the existing intent is returned — re-issuing a create
    /// with the same token never double-allocates.
    pub async fn provision<F, Fut>(
        &self,
        plan: &ResourceIntentPlan,
        create: F,
    ) -> Result<ResourceIntent>
    where
        F: FnOnce(ResourceIntent) -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        // R1: persist-before-allocate.
        let intent = self.commit_intent(plan).await?;

        // Idempotency is state-aware. Teardown is monotonic: a retry must never
        // enter allocation after cleanup has begun, even if a crash prevented
        // the earlier attempt from writing R2.
        match intent.state {
            ResourceIntentState::Terminating | ResourceIntentState::Terminated => {
                return Err(Error::generic(format!(
                    "refusing allocation for resource intent '{}' in '{}' state",
                    intent.id,
                    intent.state.as_db_str()
                )));
            }
            ResourceIntentState::Running if !intent.has_identity() => {
                return Err(Error::generic(format!(
                    "resource intent '{}' is running without a recorded identity",
                    intent.id
                )));
            }
            ResourceIntentState::Running => return Ok(intent),
            ResourceIntentState::Failed if intent.has_identity() => {
                let identity =
                    intent.resource_identity.as_deref().expect("has_identity checked above");
                return self.record_identity(&intent.id, identity).await;
            }
            ResourceIntentState::Creating | ResourceIntentState::Failed => {}
        }

        // Allocation side effect runs strictly AFTER the durable intent commit.
        let identity = create(intent.clone()).await?;

        // R2: record the association as soon as it is known.
        self.record_identity(&intent.id, &identity).await
    }

    /// Run an idempotent allocation while fencing teardown on the owning branch.
    ///
    /// The intent is committed before this transaction begins, preserving R1
    /// across a process crash. The branch-row write lock then serializes the
    /// final active-state check, external allocation, and R2 writeback with both
    /// explicit and stale-owner termination. This deliberately holds a local
    /// ledger transaction across the substrate call: without that fence cleanup
    /// could confirm absence and commit `terminated` immediately before a
    /// delayed allocator creates the resource.
    pub async fn provision_fenced<T, F, Fut>(
        &self,
        plan: &ResourceIntentPlan,
        create: F,
    ) -> Result<(T, ResourceIntent)>
    where
        F: FnOnce(ResourceIntent) -> Fut,
        Fut: std::future::Future<Output = Result<(T, String)>>,
    {
        let committed = self.commit_intent(plan).await?;
        let lock_sql = portable(
            &self.pool,
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = ?",
        )
        .await?;
        let select_sql = portable(&self.pool, &format!("{SELECT_INTENT} WHERE id = ?")).await?;
        let update_sql = portable(
            &self.pool,
            r#"
            UPDATE resource_intents
            SET resource_identity = ?, state = 'running', last_seen = ?
            WHERE id = ?
              AND state IN ('creating', 'running', 'failed')
              AND (resource_identity IS NULL OR resource_identity = ?)
            "#,
        )
        .await?;

        let mut tx = self.pool.begin().await?;
        if sqlx::query(&lock_sql)
            .bind(&committed.branch_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 0
        {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "cannot allocate resource intent '{}': owning branch '{}' is missing",
                committed.id, committed.branch_id
            )));
        }
        let row = sqlx::query(&select_sql).bind(&committed.id).fetch_one(&mut *tx).await?;
        let intent = map_intent_row(&row)?;
        if intent.branch_id != plan.branch_id
            || intent.provider != plan.provider
            || intent.resource_kind != plan.resource_kind
            || intent.planned_name != plan.planned_name
            || intent.idempotency_token != plan.idempotency_token
        {
            tx.rollback().await?;
            return Err(Error::generic(
                "resource allocation plan changed while acquiring its teardown fence",
            ));
        }
        if matches!(
            intent.state,
            ResourceIntentState::Terminating | ResourceIntentState::Terminated
        ) {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "refusing allocation for resource intent '{}' in '{}' state",
                intent.id,
                intent.state.as_db_str()
            )));
        }

        let (allocated, identity) = match create(intent.clone()).await {
            Ok(result) => result,
            Err(error) => {
                tx.rollback().await?;
                return Err(error);
            }
        };
        if intent.resource_identity.as_deref().is_some_and(|existing| existing != identity) {
            tx.rollback().await?;
            return Err(Error::generic(
                "idempotent allocation returned an identity different from the durable intent",
            ));
        }
        let now = db_now_conn(&mut tx).await?;
        if sqlx::query(&update_sql)
            .bind(&identity)
            .bind(&now)
            .bind(&intent.id)
            .bind(&identity)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 0
        {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "resource intent '{}' lost allocation authority before R2",
                intent.id
            )));
        }
        tx.commit().await?;
        let intent = self
            .get(&intent.id)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after fenced R2 writeback"))?;
        Ok((allocated, intent))
    }

    /// Promote a session-owned resource intent to a **persistent** one: prefix
    /// its `resource_kind` with `persistent-`.
    ///
    /// `commit_intent` fixes `resource_kind` at R1 because the kind names what
    /// was allocated, and that never changes. What this rewrites is the *other*
    /// thing the kind encodes — who is entitled to destroy the resource. A
    /// session-owned intent is discharged when the process that allocated it
    /// dies; a persistent one is discharged only by an explicit removal
    /// request. A run that has decided its workspace holds the only copy of
    /// some work needs exactly that transition, and needs it to be **durable**:
    /// the decision has to outlive the deciding process, so it cannot be a flag
    /// in that process's memory or an argument to a worker that may be killed.
    ///
    /// Deliberately one-way. There is no demotion: the caller of a promotion is
    /// asserting "destroying this would lose work", and nothing that later
    /// forgets why would be entitled to withdraw it. Reclamation is still
    /// available, through the ordinary explicit path (`mark_terminating` +
    /// confirm-before-terminal, as driven by `ah branch rm`).
    ///
    /// **Idempotent (R2).** Re-promoting an already persistent intent returns
    /// the row unchanged rather than stacking another prefix, so a retried or
    /// duplicated promotion is harmless.
    ///
    /// **Never resurrects a terminal intent (R2's confirm-before-terminal).**
    /// The transition is refused once deletion has been requested or observed:
    /// a `terminating` intent may already have had its substrate destroyed, and
    /// promoting it would durably assert that a resource which no longer exists
    /// must be kept forever.
    pub async fn promote_intent_to_persistent(&self, intent_id: &str) -> Result<ResourceIntent> {
        let intent = self.get(intent_id).await?.ok_or_else(|| {
            Error::generic(format!(
                "cannot promote missing resource intent '{intent_id}' to persistent"
            ))
        })?;
        if intent.resource_kind.starts_with(PERSISTENT_RESOURCE_KIND_PREFIX) {
            return Ok(intent);
        }
        if !matches!(
            intent.state,
            ResourceIntentState::Creating | ResourceIntentState::Running
        ) {
            return Err(Error::generic(format!(
                "cannot promote resource intent '{intent_id}' to persistent: it is '{}'",
                intent.state.as_db_str()
            )));
        }
        let promoted_kind = format!("{PERSISTENT_RESOURCE_KIND_PREFIX}{}", intent.resource_kind);
        let now = db_now(&self.pool).await?;
        // Compare-and-set on the kind we read, so a concurrent promotion cannot
        // double-prefix and a concurrent teardown cannot be overtaken.
        let sql = portable(
            &self.pool,
            r#"
            UPDATE resource_intents
            SET resource_kind = ?, last_seen = ?
            WHERE id = ?
              AND resource_kind = ?
              AND state IN ('creating', 'running')
            "#,
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(&promoted_kind)
            .bind(&now)
            .bind(intent_id)
            .bind(&intent.resource_kind)
            .execute(&self.pool)
            .await?;
        let current = self.get(intent_id).await?.ok_or_else(|| {
            Error::generic("resource intent vanished after persistence promotion")
        })?;
        if result.rows_affected() == 0 {
            // Lost the race. A concurrent promotion is the same outcome the
            // caller asked for, so report success; anything else is a genuine
            // refusal.
            if current.resource_kind.starts_with(PERSISTENT_RESOURCE_KIND_PREFIX) {
                return Ok(current);
            }
            return Err(Error::generic(format!(
                "cannot promote resource intent '{intent_id}' to persistent: it changed concurrently"
            )));
        }
        Ok(current)
    }

    /// Request deletion: advance the intent to `terminating`. The resource is
    /// not yet confirmed gone; the terminal write happens in
    /// [`mark_terminated`](Self::mark_terminated).
    pub async fn mark_terminating(&self, intent_id: &str) -> Result<ResourceIntent> {
        let branch_sql = portable(
            &self.pool,
            "SELECT branch_id FROM resource_intents WHERE id = ?",
        )
        .await?;
        let lock_sql = portable(
            &self.pool,
            r#"
            UPDATE resource_branches
            SET last_seen = last_seen
            WHERE id = (
                SELECT branch_id FROM resource_intents WHERE id = ?
            )
            "#,
        )
        .await?;
        let update_sql = portable(
            &self.pool,
            r#"
            UPDATE resource_intents
            SET state = 'terminating', last_seen = ?
            WHERE id = ? AND state IN ('creating', 'running', 'terminating')
            "#,
        )
        .await?;

        let mut tx = self.pool.begin().await?;
        // This must be the transaction's first statement. A deferred SQLite
        // transaction that reads the intent and only then attempts this write
        // can fail its read-to-write upgrade immediately with SQLITE_BUSY when
        // another connection already owns the writer slot; busy_timeout cannot
        // wait out that deadlock. Acquiring write authority through the intent
        // subquery makes ordinary writer contention wait at a safe boundary.
        if sqlx::query(&lock_sql).bind(intent_id).execute(&mut *tx).await?.rows_affected() == 0 {
            let branch = sqlx::query(&branch_sql).bind(intent_id).fetch_optional(&mut *tx).await?;
            tx.rollback().await?;
            return match branch {
                Some(row) => {
                    let branch_id = row.try_get::<String, _>("branch_id")?;
                    Err(Error::generic(format!(
                        "cannot terminate resource intent '{intent_id}': owning branch '{branch_id}' is missing"
                    )))
                }
                None => Err(Error::generic(format!(
                    "cannot transition missing resource intent '{intent_id}' to 'terminating'"
                ))),
            };
        }
        let now = db_now_conn(&mut tx).await?;
        if sqlx::query(&update_sql)
            .bind(&now)
            .bind(intent_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 0
        {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "cannot transition resource intent '{intent_id}' to 'terminating': transition is not allowed"
            )));
        }
        tx.commit().await?;
        self.get(intent_id)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after terminating transition"))
    }

    /// Atomically request stale-owner teardown only if the owning branch's
    /// heartbeat has not changed since the reconciler observed it. A concurrent
    /// healthy-owner heartbeat therefore fences deletion instead of losing a
    /// check-then-delete race.
    pub async fn mark_terminating_if_owner_unchanged(
        &self,
        intent_id: &str,
        branch_id: &str,
        observed_branch_last_seen: &str,
    ) -> Result<Option<ResourceIntent>> {
        let lock_sql = portable(
            &self.pool,
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = ?",
        )
        .await?;
        let read_sql = portable(
            &self.pool,
            "SELECT last_seen FROM resource_branches WHERE id = ?",
        )
        .await?;
        let update_sql = portable(
            &self.pool,
            r#"
            UPDATE resource_intents
            SET state = 'terminating', last_seen = ?
            WHERE id = ?
              AND state IN ('creating', 'running')
              AND branch_id = ?
            "#,
        )
        .await?;

        let mut tx = self.pool.begin().await?;
        if sqlx::query(&lock_sql).bind(branch_id).execute(&mut *tx).await?.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        let current = sqlx::query(&read_sql)
            .bind(branch_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get::<String, _>("last_seen")?;
        if current != observed_branch_last_seen {
            tx.rollback().await?;
            return Ok(None);
        }
        let now = db_now_conn(&mut tx).await?;
        let result = sqlx::query(&update_sql)
            .bind(&now)
            .bind(intent_id)
            .bind(branch_id)
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        self.get(intent_id).await
    }

    /// Mark a creation attempt as failed (releasing the intent for retry).
    pub async fn mark_failed(&self, intent_id: &str) -> Result<ResourceIntent> {
        self.set_state(intent_id, ResourceIntentState::Failed).await
    }

    /// **Confirm-before-terminal.** Advance the intent to `terminated` **only**
    /// when the caller passes evidence (`confirm_gone == true`) that the
    /// provider has confirmed the resource is gone. Without that evidence the
    /// transition is refused and the intent keeps its current (non-terminal)
    /// state, so terminal state is an *observation*, never an *intention*.
    pub async fn mark_terminated(
        &self,
        intent_id: &str,
        confirm_gone: bool,
    ) -> Result<ResourceIntent> {
        if !confirm_gone {
            return Err(Error::generic(format!(
                "refusing to mark resource intent '{intent_id}' terminated without \
                 confirmation that the resource is gone (confirm-before-terminal)"
            )));
        }
        self.set_state(intent_id, ResourceIntentState::Terminated).await
    }

    /// Reopen a `terminated` intent whose resource the provider has since
    /// observed to be **present**, returning it to `terminating` so the normal
    /// confirmed cleanup can run again.
    ///
    /// Terminal state is an observation (see [`mark_terminated`](Self::mark_terminated));
    /// when a later, authoritative observation contradicts it, keeping the
    /// row terminal would hide a live resource from every reclaim path. Refused
    /// without that evidence (`observed_present`), and only from `terminated`.
    pub async fn reopen_terminated(
        &self,
        intent_id: &str,
        observed_present: bool,
    ) -> Result<ResourceIntent> {
        if !observed_present {
            return Err(Error::generic(format!(
                "refusing to reopen terminated resource intent '{intent_id}' without \
                 an observation that its resource is still present"
            )));
        }
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            "UPDATE resource_intents SET state = 'terminating', last_seen = ? \
             WHERE id = ? AND state = 'terminated'",
        )
        .await?;
        let result = sqlx::query(&sql).bind(&now).bind(intent_id).execute(&self.pool).await?;
        if result.rows_affected() == 0 {
            return Err(Error::generic(format!(
                "cannot reopen resource intent '{intent_id}': it is missing or not terminated"
            )));
        }
        self.get(intent_id)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after reopening"))
    }

    async fn set_state(
        &self,
        intent_id: &str,
        state: ResourceIntentState,
    ) -> Result<ResourceIntent> {
        let now = db_now(&self.pool).await?;
        let allowed_states = match state {
            ResourceIntentState::Terminating => "'creating', 'running', 'terminating'",
            ResourceIntentState::Terminated => "'terminating', 'terminated'",
            ResourceIntentState::Failed => "'creating', 'running', 'failed'",
            ResourceIntentState::Creating | ResourceIntentState::Running => {
                return Err(Error::generic(format!(
                    "direct transition to '{}' is not supported",
                    state.as_db_str()
                )));
            }
        };
        let sql = portable(
            &self.pool,
            &format!(
                "UPDATE resource_intents SET state = ?, last_seen = ? \
                 WHERE id = ? AND state IN ({allowed_states})"
            ),
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(state.as_db_str())
            .bind(&now)
            .bind(intent_id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::generic(format!(
                "cannot transition resource intent '{intent_id}' to '{}': intent is missing or transition is not allowed",
                state.as_db_str()
            )));
        }
        self.get(intent_id)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after state update"))
    }

    /// Fetch a single intent by id.
    pub async fn get(&self, intent_id: &str) -> Result<Option<ResourceIntent>> {
        let sql = portable(&self.pool, &format!("{SELECT_INTENT} WHERE id = ?")).await?;
        let row = sqlx::query(&sql).bind(intent_id).fetch_optional(&self.pool).await?;
        row.as_ref().map(map_intent_row).transpose()
    }

    /// Fetch a single intent by its idempotency token.
    pub async fn get_by_token(&self, token: &str) -> Result<Option<ResourceIntent>> {
        let sql = portable(
            &self.pool,
            &format!("{SELECT_INTENT} WHERE idempotency_token = ?"),
        )
        .await?;
        let row = sqlx::query(&sql).bind(token).fetch_optional(&self.pool).await?;
        row.as_ref().map(map_intent_row).transpose()
    }

    /// List every intent for a branch, oldest first.
    pub async fn list_for_branch(&self, branch_id: &str) -> Result<Vec<ResourceIntent>> {
        let sql = portable(
            &self.pool,
            &format!("{SELECT_INTENT} WHERE branch_id = ? ORDER BY created_at ASC, id ASC"),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(branch_id).fetch_all(&self.pool).await?;
        rows.iter().map(map_intent_row).collect()
    }

    /// List every **active** intent for a provider (the M3 reconciler's working
    /// set): `creating`, `running`, or `terminating` — the states that still
    /// need reconciling against substrate inventory. `terminated`/`failed` rows
    /// are excluded (their lifecycle is closed). Oldest first.
    pub async fn list_active(&self, provider: ResourceProvider) -> Result<Vec<ResourceIntent>> {
        let sql = portable(
            &self.pool,
            &format!(
                "{SELECT_INTENT} WHERE provider = ? \
                 AND state IN ('creating', 'running', 'terminating') \
                 ORDER BY created_at ASC, id ASC"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(provider.as_db_str()).fetch_all(&self.pool).await?;
        rows.iter().map(map_intent_row).collect()
    }

    /// Renew an intent row's `last_seen` **without** changing its state — the
    /// reconciler's "resource present + owner alive → renew last_seen" step
    /// (§4). This proves the *resource* still exists; it deliberately does NOT
    /// touch the owning branch's `last_seen` (which reflects session activity,
    /// not reconcile passes — see [`ensure_branch`](Self::ensure_branch)), so
    /// the salvage window can still expire for a genuinely abandoned branch.
    pub async fn renew_last_seen(&self, intent_id: &str) -> Result<()> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            "UPDATE resource_intents SET last_seen = ? WHERE id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(&now).bind(intent_id).execute(&self.pool).await?;
        Ok(())
    }

    /// The owning branch's `last_seen` (RFC-3339 UTC), or `None` if the branch
    /// row is absent. The reconciler measures the **salvage window** from this:
    /// an intent whose branch has not been seen for longer than the window has
    /// an owner that is gone/abandoned, and is reaped (§4).
    pub async fn branch_last_seen(&self, branch_id: &str) -> Result<Option<String>> {
        let sql = portable(
            &self.pool,
            "SELECT last_seen FROM resource_branches WHERE id = ? LIMIT 1",
        )
        .await?;
        let row = sqlx::query(&sql).bind(branch_id).fetch_optional(&self.pool).await?;
        match row {
            Some(r) => Ok(Some(r.try_get::<String, _>("last_seen")?)),
            None => Ok(None),
        }
    }

    /// List every branch (ownership root) with its `created_at` and
    /// `last_seen` — the input for `ah branch list`'s per-branch
    /// age/last-activity + abandonment flagging (§6). Ordered by
    /// `last_seen` ascending (least-recently-active first).
    pub async fn list_branches(&self) -> Result<Vec<BranchRecord>> {
        let sql = portable(
            &self.pool,
            "SELECT id, created_at, last_seen FROM resource_branches ORDER BY last_seen ASC",
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(&self.pool).await?;
        rows.iter()
            .map(|r| {
                Ok(BranchRecord {
                    id: r.try_get("id")?,
                    created_at: r.try_get("created_at")?,
                    last_seen: r.try_get("last_seen")?,
                })
            })
            .collect()
    }
}

/// Name of the hosted resource-ledger clearing function: a SECURITY DEFINER
/// PL/pgSQL function in `public`, owned by the platform schema-owner role, with
/// a pinned `search_path` and EXECUTE granted only to the request role.
/// `ah-migrate` converges it and the real-hosted boot check in ah-rest-server
/// refuses startup when its hardening drifts.
///
/// Organization deletion must clear the organization's `resource_branches`
/// (and, by `ON DELETE CASCADE`, their `resource_intents`) before the tenant
/// row: neither `owner_org_id` foreign key has an `ON DELETE` action. The
/// request role holds no DELETE on `resource_branches`, because the cascade
/// runs as the table owner, around the intents' own row security, and could
/// remove a row the deleting organization cannot see. The function is the one
/// path that clears a branch, and only after proving, with every intent
/// visible to it, that the cascade removes nothing but the signed
/// organization's own terminated intents (see
/// [`hosted_org_resource_ledger_clear_body`]). Called with `p_clear = false`
/// it only reports, so organization deletion can refuse to close billing while
/// an intent is live (`Hosted-Tenant-Isolation.md`, design rule 9).
pub const HOSTED_ORG_RESOURCE_LEDGER_CLEAR_FUNCTION: &str = "org_resource_ledger_clear";

/// The clearing function's parameter list, as `pg_get_function_arguments`
/// prints it.
pub const HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENTS: &str = "p_clear boolean";

/// The clearing function's argument types alone (its identity for ACL
/// statements).
pub const HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENT_TYPES: &str = "boolean";

/// The clearing function's result type as `pg_get_function_result` prints it:
/// the number of intents that block clearing, and the number of branches the
/// call deleted (always 0 unless `p_clear` and nothing blocked).
pub const HOSTED_ORG_RESOURCE_LEDGER_CLEAR_RESULT: &str = "TABLE(blocking bigint, cleared bigint)";

/// The clearing function's pinned `search_path` (`pg_catalog` first, so no
/// object in `public` can shadow a built-in operator or function in its body).
pub const HOSTED_ORG_RESOURCE_LEDGER_CLEAR_SEARCH_PATH: &str = "pg_catalog, public";

/// The SELECT-only policy on `resource_intents` through which the clearing
/// function's owner (the platform schema-owner role) sees **every** intent
/// attached to one of the signed organization's own branches, whoever owns
/// the intent. The tenant policy shows it only the organization's own intents,
/// and a foreign or NULL-owner intent on one of those branches is exactly what
/// the cascade must not remove unseen. It never applies to the request role.
pub const HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY: &str = "ah_owner_org_resource_ledger_clear";

/// The `USING` expression of [`HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY`] for
/// the platform security schema `security_schema` (an already-quoted
/// identifier): the intent hangs off a branch of the signed organization.
/// Without a signed organization it matches nothing. It is written the way
/// PostgreSQL deparses it (no `AS` before the alias), so the boot check can
/// compare it with the catalog after removing only whitespace, parentheses,
/// quotes and the `public.` qualifier.
pub fn hosted_org_resource_ledger_clear_policy_using(security_schema: &str) -> String {
    format!(
        "branch_id IN (SELECT branch.id FROM public.resource_branches branch \
         WHERE branch.owner_org_id::text = {security_schema}.current_org_id())"
    )
}

/// The clearing function's exact PL/pgSQL body, for the platform security
/// schema `security_schema` (an already-quoted identifier).
///
/// 1. Without a signed organization it raises: clearing is never anonymous.
/// 2. It locks the signed organization's branches `FOR UPDATE` first.
///    Committing a new intent takes a `KEY SHARE` lock on its branch (the
///    foreign-key check), which conflicts, so from here on no intent can be
///    attached to a branch this call may delete.
/// 3. It counts the **blocking** intents: every intent of the organization
///    that is not `terminated` (on any branch), and every intent on one of the
///    organization's branches that is not `terminated` or that another owner
///    holds (another organization, or a NULL-owner local/deployment row). The
///    owner sees the latter through
///    [`HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY`]; the organization's own
///    view could not.
/// 4. Only with `p_clear` and nothing blocking does it delete the
///    organization's branches. Their intents, all the organization's own and
///    all terminated, go with them by cascade.
pub fn hosted_org_resource_ledger_clear_body(security_schema: &str) -> String {
    format!(
        "
DECLARE
    v_org text := {security_schema}.current_org_id();
    v_blocking bigint;
    v_cleared bigint := 0;
BEGIN
    IF v_org IS NULL THEN
        RAISE EXCEPTION 'org_resource_ledger_clear needs a signed organization context'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    PERFORM 1 FROM public.resource_branches AS branch
     WHERE branch.owner_org_id::text = v_org
       FOR UPDATE;
    SELECT count(*) INTO v_blocking
      FROM public.resource_intents AS intent
     WHERE (intent.owner_org_id::text = v_org AND intent.state <> 'terminated')
        OR (intent.branch_id IN (SELECT branch.id FROM public.resource_branches AS branch
                                  WHERE branch.owner_org_id::text = v_org)
            AND (intent.state <> 'terminated'
                 OR intent.owner_org_id IS NULL
                 OR intent.owner_org_id::text <> v_org));
    IF p_clear AND v_blocking = 0 THEN
        DELETE FROM public.resource_branches AS branch
         WHERE branch.owner_org_id::text = v_org;
        GET DIAGNOSTICS v_cleared = ROW_COUNT;
    END IF;
    RETURN QUERY SELECT v_blocking, v_cleared;
END
"
    )
}

/// The resource-intent ledger as one organization's hosted request traffic
/// sees it (Task-Resource-Management R1/R2 over the REST transport).
///
/// On hosted PostgreSQL `resource_intents` is under forced tenant row-level
/// security keyed by `owner_org_id`, so every operation here runs in its own
/// [`Database::begin_tenant_tx`] for the store's organization, and every row
/// it writes carries that organization as `owner_org_id`: a hosted write never
/// produces a NULL-owner row. Every statement also names the owner
/// explicitly, so on SQLite (an ordinary transaction, no row security) the
/// store still reads and advances only its own organization's intents.
///
/// NULL-owner rows (the local daemon's and ah-cli's intents, and any hosted
/// row written before this store existed) and other organizations' rows are
/// invisible to it. The deployment-wide reconciler/reaper keeps using the
/// plain-pool [`ResourceIntentStore`] on the local daemon database.
///
/// Every write is its transaction's first statement, so on SQLite it waits
/// on `busy_timeout` behind a concurrent writer instead of failing a deferred
/// read-to-write upgrade with `SQLITE_BUSY`.
#[derive(Clone)]
pub struct TenantResourceIntentStore {
    database: Database,
    tenant: TenantContext,
}

impl TenantResourceIntentStore {
    /// Create the store for `tenant` over `database`. Hosted request paths
    /// must use the request `Database` that carries the signed org-context
    /// authority; PostgreSQL refuses the transaction without it.
    pub fn new(database: &Database, tenant: &TenantContext) -> Self {
        Self {
            database: database.clone(),
            tenant: tenant.clone(),
        }
    }

    fn org_id(&self) -> &str {
        self.tenant.org_id().as_str()
    }

    async fn begin(&self) -> Result<Transaction<'_, Any>> {
        self.database.begin_tenant_tx(self.org_id()).await
    }

    /// Commit the branch (ownership root) row, owned by this organization, if
    /// it does not already exist; refresh `last_seen` if this organization
    /// already owns it.
    ///
    /// The row carries this organization as `owner_org_id`, the column hosted
    /// PostgreSQL's forced row-level security on `resource_branches` is keyed
    /// by. A branch id already committed by another organization, or by the
    /// local daemon or CLI (NULL owner), is never adopted or refreshed: the
    /// conflict arm only updates a row whose owner is this organization, and
    /// the call is refused when it touched no row. The statement is the
    /// transaction's only one, so on SQLite it waits on `busy_timeout` behind
    /// a concurrent writer.
    pub async fn ensure_branch(&self, branch_id: &str) -> Result<()> {
        let now = db_now(self.database.pool()).await?;
        let mut tx = self.begin().await?;
        let owner = owner_bind(&mut tx);
        let sql = portable_conn(
            &mut tx,
            &format!(
                "INSERT INTO resource_branches (id, created_at, last_seen, owner_org_id) \
                 VALUES (?, ?, ?, {owner}) \
                 ON CONFLICT (id) DO UPDATE SET last_seen = excluded.last_seen \
                 WHERE resource_branches.owner_org_id = excluded.owner_org_id"
            ),
        );
        let touched = sqlx::query(&sql)
            .bind(branch_id)
            .bind(&now)
            .bind(&now)
            .bind(self.org_id())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if touched == 0 {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "resource branch '{branch_id}' already exists and belongs to another owner"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// **R1: persist intent before allocation**, owned by this organization.
    ///
    /// The insert is the transaction's first statement and carries the
    /// branch-before-resource check (`WHERE EXISTS` on the owning branch,
    /// which must be this organization's own: an intent is never attached to
    /// another organization's or a NULL-owner branch).
    /// Idempotent by token: a re-issue returns this organization's existing
    /// row unchanged. A token already bound to another organization's (or a
    /// NULL-owner) intent, or to a different plan, is refused.
    pub async fn commit_intent(&self, plan: &ResourceIntentPlan) -> Result<ResourceIntent> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = db_now(self.database.pool()).await?;
        let mut tx = self.begin().await?;
        let owner = owner_bind(&mut tx);
        let insert = portable_conn(
            &mut tx,
            &format!(
                "INSERT INTO resource_intents ( \
                     id, branch_id, provider, resource_kind, planned_name, \
                     idempotency_token, state, resource_identity, created_at, last_seen, \
                     owner_org_id \
                 ) \
                 SELECT ?, ?, ?, ?, ?, ?, 'creating', NULL, ?, ?, {owner} \
                 WHERE EXISTS ( \
                     SELECT 1 FROM resource_branches WHERE id = ? AND owner_org_id = {owner} \
                 ) \
                 ON CONFLICT (idempotency_token) DO NOTHING"
            ),
        );
        sqlx::query(&insert)
            .bind(&id)
            .bind(&plan.branch_id)
            .bind(plan.provider.as_db_str())
            .bind(&plan.resource_kind)
            .bind(&plan.planned_name)
            .bind(&plan.idempotency_token)
            .bind(&now)
            .bind(&now)
            .bind(self.org_id())
            .bind(&plan.branch_id)
            .bind(self.org_id())
            .execute(&mut *tx)
            .await?;

        let by_token = portable_conn(
            &mut tx,
            &format!("{SELECT_INTENT_WITH_OWNER} WHERE idempotency_token = ?"),
        );
        let row = sqlx::query(&by_token)
            .bind(&plan.idempotency_token)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            let branch_sql = portable_conn(
                &mut tx,
                &format!(
                    "SELECT 1 FROM resource_branches \
                     WHERE id = ? AND owner_org_id = {owner} LIMIT 1"
                ),
            );
            let branch_exists = sqlx::query(&branch_sql)
                .bind(&plan.branch_id)
                .bind(self.org_id())
                .fetch_optional(&mut *tx)
                .await?
                .is_some();
            tx.rollback().await?;
            return Err(if branch_exists {
                Error::generic(format!(
                    "idempotency token '{}' is already bound to another owner's resource intent",
                    plan.idempotency_token
                ))
            } else {
                Error::generic(format!(
                    "cannot commit resource intent: owning branch '{}' does not exist \
                     (branch must be committed before its first resource intent)",
                    plan.branch_id
                ))
            });
        };
        let owner: Option<String> = row.try_get("owner_org_id_text")?;
        if owner.as_deref() != Some(self.org_id()) {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "idempotency token '{}' is already bound to another owner's resource intent",
                plan.idempotency_token
            )));
        }
        let intent = map_intent_row(&row)?;
        if intent.branch_id != plan.branch_id
            || intent.provider != plan.provider
            || intent.resource_kind != plan.resource_kind
            || intent.planned_name != plan.planned_name
        {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "idempotency token '{}' is already bound to a different resource plan",
                plan.idempotency_token
            )));
        }
        tx.commit().await?;
        Ok(intent)
    }

    /// **R2: record the association as soon as it is known**, for one of this
    /// organization's intents.
    pub async fn record_identity(&self, intent_id: &str, identity: &str) -> Result<ResourceIntent> {
        let now = db_now(self.database.pool()).await?;
        let mut tx = self.begin().await?;
        let owner = owner_bind(&mut tx);
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE resource_intents \
                 SET resource_identity = ?, state = 'running', last_seen = ? \
                 WHERE id = ? AND owner_org_id = {owner} \
                   AND state IN ('creating', 'running', 'failed') \
                   AND (resource_identity IS NULL OR resource_identity = ?)"
            ),
        );
        let result = sqlx::query(&sql)
            .bind(identity)
            .bind(&now)
            .bind(intent_id)
            .bind(self.org_id())
            .bind(identity)
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "cannot record identity for '{intent_id}': intent is missing, terminating, terminal, or bound to another identity"
            )));
        }
        let intent = self.get_in(&mut tx, intent_id).await?;
        tx.commit().await?;
        intent.ok_or_else(|| Error::generic("resource intent vanished after record_identity"))
    }

    /// The **plan -> commit-intent -> create -> record-identity** helper, with
    /// exactly the state handling of [`ResourceIntentStore::provision`].
    pub async fn provision<F, Fut>(
        &self,
        plan: &ResourceIntentPlan,
        create: F,
    ) -> Result<ResourceIntent>
    where
        F: FnOnce(ResourceIntent) -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        let intent = self.commit_intent(plan).await?;
        match intent.state {
            ResourceIntentState::Terminating | ResourceIntentState::Terminated => {
                return Err(Error::generic(format!(
                    "refusing allocation for resource intent '{}' in '{}' state",
                    intent.id,
                    intent.state.as_db_str()
                )));
            }
            ResourceIntentState::Running if !intent.has_identity() => {
                return Err(Error::generic(format!(
                    "resource intent '{}' is running without a recorded identity",
                    intent.id
                )));
            }
            ResourceIntentState::Running => return Ok(intent),
            ResourceIntentState::Failed if intent.has_identity() => {
                let identity =
                    intent.resource_identity.as_deref().expect("has_identity checked above");
                return self.record_identity(&intent.id, identity).await;
            }
            ResourceIntentState::Creating | ResourceIntentState::Failed => {}
        }
        let identity = create(intent.clone()).await?;
        self.record_identity(&intent.id, &identity).await
    }

    /// Request deletion of one of this organization's intents: advance it to
    /// `terminating` under the owning branch's row lock, exactly like
    /// [`ResourceIntentStore::mark_terminating`].
    pub async fn mark_terminating(&self, intent_id: &str) -> Result<ResourceIntent> {
        let mut tx = self.begin().await?;
        let owner = owner_bind(&mut tx);
        // The transaction's first statement is this write (see
        // `ResourceIntentStore::mark_terminating`), and the intent subquery
        // only resolves this organization's intent. The branch is reached
        // only through that intent (which `commit_intent` attaches to this
        // organization's own branch), so the lock names no branch owner and a
        // branch committed before `resource_branches.owner_org_id` existed
        // stays lockable on SQLite. On hosted PostgreSQL the branch's own
        // forced row security additionally hides every other owner's branch
        // (`UPDATE (last_seen)` is the only UPDATE the request role holds).
        let lock_sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE resource_branches SET last_seen = last_seen \
                 WHERE id = ( \
                     SELECT branch_id FROM resource_intents \
                     WHERE id = ? AND owner_org_id = {owner} \
                 )"
            ),
        );
        let locked = sqlx::query(&lock_sql)
            .bind(intent_id)
            .bind(self.org_id())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if locked == 0 {
            let branch = self.get_in(&mut tx, intent_id).await?;
            tx.rollback().await?;
            return match branch {
                Some(intent) => Err(Error::generic(format!(
                    "cannot terminate resource intent '{intent_id}': owning branch '{}' is missing",
                    intent.branch_id
                ))),
                None => Err(Error::generic(format!(
                    "cannot transition missing resource intent '{intent_id}' to 'terminating'"
                ))),
            };
        }
        let now = db_now_conn(&mut tx).await?;
        let update_sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE resource_intents SET state = 'terminating', last_seen = ? \
                 WHERE id = ? AND owner_org_id = {owner} \
                   AND state IN ('creating', 'running', 'terminating')"
            ),
        );
        let updated = sqlx::query(&update_sql)
            .bind(&now)
            .bind(intent_id)
            .bind(self.org_id())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if updated == 0 {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "cannot transition resource intent '{intent_id}' to 'terminating': transition is not allowed"
            )));
        }
        let intent = self.get_in(&mut tx, intent_id).await?;
        tx.commit().await?;
        intent
            .ok_or_else(|| Error::generic("resource intent vanished after terminating transition"))
    }

    /// **Confirm-before-terminal** for one of this organization's intents:
    /// refused without `confirm_gone`, exactly like
    /// [`ResourceIntentStore::mark_terminated`].
    pub async fn mark_terminated(
        &self,
        intent_id: &str,
        confirm_gone: bool,
    ) -> Result<ResourceIntent> {
        if !confirm_gone {
            return Err(Error::generic(format!(
                "refusing to mark resource intent '{intent_id}' terminated without \
                 confirmation that the resource is gone (confirm-before-terminal)"
            )));
        }
        let now = db_now(self.database.pool()).await?;
        let mut tx = self.begin().await?;
        let owner = owner_bind(&mut tx);
        let sql = portable_conn(
            &mut tx,
            &format!(
                "UPDATE resource_intents SET state = 'terminated', last_seen = ? \
                 WHERE id = ? AND owner_org_id = {owner} \
                   AND state IN ('terminating', 'terminated')"
            ),
        );
        let updated = sqlx::query(&sql)
            .bind(&now)
            .bind(intent_id)
            .bind(self.org_id())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if updated == 0 {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "cannot transition resource intent '{intent_id}' to 'terminated': intent is missing or transition is not allowed"
            )));
        }
        let intent = self.get_in(&mut tx, intent_id).await?;
        tx.commit().await?;
        intent.ok_or_else(|| Error::generic("resource intent vanished after state update"))
    }

    /// Fetch one of this organization's intents by id.
    pub async fn get(&self, intent_id: &str) -> Result<Option<ResourceIntent>> {
        let mut tx = self.begin().await?;
        let intent = self.get_in(&mut tx, intent_id).await?;
        tx.commit().await?;
        Ok(intent)
    }

    /// Every **active** intent of this organization for `provider`
    /// (`creating`, `running` or `terminating`), oldest first.
    pub async fn list_active(&self, provider: ResourceProvider) -> Result<Vec<ResourceIntent>> {
        let mut tx = self.begin().await?;
        let owner = owner_bind(&mut tx);
        let sql = portable_conn(
            &mut tx,
            &format!(
                "{SELECT_INTENT} WHERE provider = ? AND owner_org_id = {owner} \
                 AND state IN ('creating', 'running', 'terminating') \
                 ORDER BY created_at ASC, id ASC"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(provider.as_db_str())
            .bind(self.org_id())
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        rows.iter().map(map_intent_row).collect()
    }

    async fn get_in(
        &self,
        tx: &mut Transaction<'_, Any>,
        intent_id: &str,
    ) -> Result<Option<ResourceIntent>> {
        let owner = owner_bind(tx);
        let sql = portable_conn(
            tx,
            &format!("{SELECT_INTENT} WHERE id = ? AND owner_org_id = {owner}"),
        );
        let row = sqlx::query(&sql)
            .bind(intent_id)
            .bind(self.org_id())
            .fetch_optional(&mut **tx)
            .await?;
        row.as_ref().map(map_intent_row).transpose()
    }
}

/// The `owner_org_id` bind: the typed UUID column on PostgreSQL, TEXT on
/// SQLite.
fn owner_bind(conn: &mut sqlx::AnyConnection) -> &'static str {
    if conn_is_postgres(conn) {
        "CAST(? AS UUID)"
    } else {
        "?"
    }
}

fn monotonic_heartbeat_timestamp(current: &str, now: &str) -> Result<String> {
    let current = chrono::DateTime::parse_from_rfc3339(current)
        .map_err(|error| Error::generic(format!("invalid branch heartbeat timestamp: {error}")))?;
    let now = chrono::DateTime::parse_from_rfc3339(now)
        .map_err(|error| Error::generic(format!("invalid database timestamp: {error}")))?;
    let after_current = current
        .checked_add_signed(chrono::Duration::milliseconds(1))
        .ok_or_else(|| Error::generic("branch heartbeat timestamp overflow"))?;
    Ok(std::cmp::max(now, after_current).to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

fn heartbeat_timestamp_is_older(current: &str, observed: &str) -> Result<bool> {
    let current = chrono::DateTime::parse_from_rfc3339(current)
        .map_err(|error| Error::generic(format!("invalid branch heartbeat timestamp: {error}")))?;
    let observed = chrono::DateTime::parse_from_rfc3339(observed).map_err(|error| {
        Error::generic(format!("invalid observed heartbeat timestamp: {error}"))
    })?;
    Ok(current < observed)
}

/// A branch (ownership root) row: its id and RFC-3339 `created_at` /
/// `last_seen` timestamps. Returned by [`ResourceIntentStore::list_branches`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRecord {
    /// The branch id (ownership root).
    pub id: String,
    /// When the branch was first committed (RFC-3339).
    pub created_at: String,
    /// The branch's last-activity timestamp (RFC-3339).
    pub last_seen: String,
}

const SELECT_INTENT: &str = r#"
SELECT id, branch_id, provider, resource_kind, planned_name, idempotency_token,
       state, resource_identity, created_at, last_seen
FROM resource_intents
"#;

/// [`SELECT_INTENT`] plus the owner as text (`owner_org_id_text`), for the
/// tenant store's idempotent re-issue check.
const SELECT_INTENT_WITH_OWNER: &str = r#"
SELECT id, branch_id, provider, resource_kind, planned_name, idempotency_token,
       state, resource_identity, created_at, last_seen,
       CAST(owner_org_id AS TEXT) AS owner_org_id_text
FROM resource_intents
"#;

fn map_intent_row(row: &sqlx::any::AnyRow) -> Result<ResourceIntent> {
    let provider: String = row.try_get("provider")?;
    let state: String = row.try_get("state")?;
    Ok(ResourceIntent {
        id: row.try_get("id")?,
        branch_id: row.try_get("branch_id")?,
        provider: ResourceProvider::from_db_str(&provider)?,
        resource_kind: row.try_get("resource_kind")?,
        planned_name: row.try_get("planned_name")?,
        idempotency_token: row.try_get("idempotency_token")?,
        state: ResourceIntentState::from_db_str(&state)?,
        resource_identity: row.try_get("resource_identity")?,
        created_at: row.try_get("created_at")?,
        last_seen: row.try_get("last_seen")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::PoolConfig;
    use crate::tenant::TenantId;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    fn plan(branch: &str, token: &str) -> ResourceIntentPlan {
        ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: ResourceProvider::Zfs,
            resource_kind: "clone".to_string(),
            planned_name: format!("tank/ah-{branch}-{token}"),
            idempotency_token: token.to_string(),
        }
    }

    /// Promotion is the durable record of "destroying this would lose work", so
    /// it has to be exactly once-effective, and it must not be able to un-finish
    /// a teardown that is already under way.
    #[tokio::test]
    async fn promoting_an_intent_to_persistent_is_idempotent_and_never_terminal() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-p").await.expect("ensure branch");
        let intent = store
            .commit_intent(&plan("branch-p", "tok-promote"))
            .await
            .expect("commit intent");
        let intent = store
            .record_identity(&intent.id, &intent.planned_name)
            .await
            .expect("record identity");

        let promoted = store
            .promote_intent_to_persistent(&intent.id)
            .await
            .expect("promote the intent");
        assert_eq!(promoted.resource_kind, "persistent-clone");
        // Everything discovery matches on is untouched.
        assert_eq!(promoted.planned_name, intent.planned_name);
        assert_eq!(promoted.resource_identity, intent.resource_identity);
        assert_eq!(promoted.idempotency_token, intent.idempotency_token);
        assert_eq!(promoted.state, ResourceIntentState::Running);

        // Idempotent: a retry must not stack a second prefix.
        let again = store
            .promote_intent_to_persistent(&intent.id)
            .await
            .expect("re-promote the same intent");
        assert_eq!(again.resource_kind, "persistent-clone");

        // Confirm-before-terminal: once deletion is requested, promotion is
        // refused rather than pinning a resource that may already be gone.
        let other = store
            .commit_intent(&plan("branch-p", "tok-terminating"))
            .await
            .expect("commit intent");
        store.mark_terminating(&other.id).await.expect("request teardown");
        let error = store
            .promote_intent_to_persistent(&other.id)
            .await
            .expect_err("a terminating intent must not be promotable");
        assert!(
            error.to_string().contains("terminating"),
            "unexpected promotion error: {error}"
        );
        assert_eq!(
            store.get(&other.id).await.expect("re-read").expect("intent").resource_kind,
            "clone",
            "a refused promotion must not have written anything"
        );
    }

    /// R1: an intent committed before allocation survives a crash injected
    /// between commit-intent and the provider create call. We commit the
    /// intent on an on-disk database, then simulate a crash (drop the process's
    /// DB handle WITHOUT ever running the allocation), reopen the database, and
    /// assert the durable `creating` row is still there with no identity.
    /// WA3b D1: a branch's genesis parent is committed with its cleanup
    /// obligation, before allocation (`specs/CLI/snapshot.md` § `ah branch
    /// create`, "Parent"). The store is told, for the branch being created,
    /// which parent its ownership root carries; `ensure_branch` of that
    /// branch writes it in the same statement, and of any other branch does
    /// not. A parent already recorded is never replaced (genesis). A branch
    /// nobody calls `ensure_branch` for (git, Btrfs) gets no ledger row.
    #[tokio::test]
    async fn the_genesis_parent_is_committed_with_the_obligation() {
        let db = Database::open_in_memory().await.expect("open db");
        let store =
            ResourceIntentStore::new(db.pool()).with_branch_parent("branch-child", "branch-parent");

        store.ensure_branch("branch-child").await.expect("ensure the child");
        assert_eq!(
            store.branch_parent("branch-child").await.unwrap().as_deref(),
            Some("branch-parent"),
            "the ownership root carries the parent from its first commit"
        );
        store.ensure_branch("branch-other").await.expect("ensure another branch");
        assert_eq!(store.branch_parent("branch-other").await.unwrap(), None);

        // Genesis: a later store naming another parent changes nothing.
        let other =
            ResourceIntentStore::new(db.pool()).with_branch_parent("branch-child", "branch-x");
        other.ensure_branch("branch-child").await.expect("refresh the child");
        assert_eq!(
            store.branch_parent("branch-child").await.unwrap().as_deref(),
            Some("branch-parent")
        );
        // A branch whose obligation row exists already (a supervised launch
        // names one) gains the parent when it had none.
        ResourceIntentStore::new(db.pool()).ensure_branch("branch-late").await.unwrap();
        ResourceIntentStore::new(db.pool())
            .with_branch_parent("branch-late", "branch-parent")
            .ensure_branch("branch-late")
            .await
            .unwrap();
        assert_eq!(
            store.branch_parent("branch-late").await.unwrap().as_deref(),
            Some("branch-parent")
        );
        assert!(!store.branch_exists("branch-never").await.unwrap());
    }

    #[tokio::test]
    async fn test_resource_intent_committed_before_allocation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("resource_intents.sqlite");
        let url = format!("sqlite:{}", path.display());

        // A mock allocator that records whether the provider create side effect
        // ever ran. It MUST remain false: the crash happens before allocation.
        let allocation_ran = Arc::new(AtomicUsize::new(0));

        {
            let db =
                Database::open(&url, &PoolConfig::default()).await.expect("open db (pre-crash)");
            {
                let store = ResourceIntentStore::new(db.pool());
                store.ensure_branch("branch-a").await.expect("ensure branch");

                // R1: persist the intent BEFORE allocation.
                let intent = store
                    .commit_intent(&plan("branch-a", "tok-crash"))
                    .await
                    .expect("commit intent");
                assert_eq!(intent.state, ResourceIntentState::Creating);
                assert!(
                    intent.resource_identity.is_none(),
                    "identity must be unset before allocation"
                );

                // The intent is durably `creating` INDEPENDENTLY of any
                // allocation: the allocator has not run.
                assert_eq!(
                    allocation_ran.load(Ordering::SeqCst),
                    0,
                    "no allocation should have run yet"
                );
            }

            // ---- crash injected here: we close `db` without allocating ----
            db.close().await;
        }

        // Reopen the same on-disk database (process restart after the crash).
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("reopen db (post-crash)");
        let store = ResourceIntentStore::new(db.pool());

        let recovered = store
            .get_by_token("tok-crash")
            .await
            .expect("query recovered intent")
            .expect("durable creating-state intent must survive the crash");
        assert_eq!(recovered.branch_id, "branch-a");
        assert_eq!(recovered.state, ResourceIntentState::Creating);
        assert!(
            recovered.resource_identity.is_none(),
            "the recovered intent must still have no allocated identity"
        );
        // The allocator never ran across the crash: nothing was allocated, yet
        // the durable trace to reconcile from remains.
        assert_eq!(allocation_ran.load(Ordering::SeqCst), 0);
    }

    /// R2 idempotency: re-issuing `provision` with the same token does not run a
    /// second allocation; there is exactly one intent row and one identity.
    #[tokio::test]
    async fn test_resource_create_idempotent_by_token() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-b").await.expect("ensure branch");

        // Count how many times the (mock) provider create side effect runs and
        // how many distinct identities it would mint.
        let allocations = Arc::new(AtomicUsize::new(0));
        let the_plan = plan("branch-b", "tok-idem");

        let make_create = |allocations: Arc<AtomicUsize>| {
            move |_intent: ResourceIntent| {
                let allocations = allocations.clone();
                async move {
                    let n = allocations.fetch_add(1, Ordering::SeqCst);
                    // A fresh (distinct) identity per allocation, so a double
                    // allocation would be observable as a changed identity.
                    Ok(format!("zfs-clone-{n}"))
                }
            }
        };

        let first = store
            .provision(&the_plan, make_create(allocations.clone()))
            .await
            .expect("first provision");
        assert_eq!(first.state, ResourceIntentState::Running);
        assert_eq!(first.resource_identity.as_deref(), Some("zfs-clone-0"));

        // Re-issue with the SAME token.
        let second = store
            .provision(&the_plan, make_create(allocations.clone()))
            .await
            .expect("second provision (same token)");

        // The allocation ran exactly once.
        assert_eq!(
            allocations.load(Ordering::SeqCst),
            1,
            "re-issuing a create with the same token must not double-allocate"
        );
        // Same intent, same identity — no second resource.
        assert_eq!(second.id, first.id);
        assert_eq!(second.resource_identity, first.resource_identity);

        // Exactly one intent row exists for the branch.
        let all = store.list_for_branch("branch-b").await.expect("list");
        assert_eq!(all.len(), 1, "exactly one intent row must exist");
    }

    /// Confirm-before-terminal: `terminated` is refused without confirmation
    /// evidence and allowed once the resource is confirmed gone.
    #[tokio::test]
    async fn test_intent_terminal_only_after_confirmed_gone() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-c").await.expect("ensure branch");

        let intent = store
            .provision(&plan("branch-c", "tok-term"), |_i| async {
                Ok("zfs-clone-term".to_string())
            })
            .await
            .expect("provision");
        let id = intent.id.clone();

        store.mark_terminating(&id).await.expect("mark terminating");

        // Without confirmation the terminal transition is refused.
        let refused = store.mark_terminated(&id, false).await;
        assert!(
            refused.is_err(),
            "terminated must be refused without confirm_gone evidence"
        );
        let still = store.get(&id).await.expect("get").expect("intent present");
        assert_eq!(
            still.state,
            ResourceIntentState::Terminating,
            "state must NOT be terminated after a refused transition"
        );

        // With confirmation it is allowed.
        let terminated = store.mark_terminated(&id, true).await.expect("confirmed terminate");
        assert_eq!(terminated.state, ResourceIntentState::Terminated);
    }

    /// A terminal row contradicted by a later observation that the resource
    /// still exists must be reopenable, or the resource is hidden from every
    /// reclaim path (observed 2026-10-07: a ZFS closure marked terminated
    /// while its clone and snapshot remained). Reopening needs that evidence
    /// and only applies to `terminated` rows.
    #[tokio::test]
    async fn a_terminated_intent_reopens_only_on_evidence_its_resource_is_present() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-r").await.expect("ensure branch");
        let intent = store
            .provision(&plan("branch-r", "tok-reopen"), |_i| async {
                Ok("zfs-clone-reopen".to_string())
            })
            .await
            .expect("provision");
        let id = intent.id.clone();

        assert!(
            store.reopen_terminated(&id, true).await.is_err(),
            "a running intent is not terminal and cannot be reopened"
        );
        store.mark_terminating(&id).await.expect("terminating");
        store.mark_terminated(&id, true).await.expect("terminated");

        assert!(
            store.reopen_terminated(&id, false).await.is_err(),
            "reopening needs an observation that the resource is present"
        );
        assert_eq!(
            store.get(&id).await.expect("get").expect("present").state,
            ResourceIntentState::Terminated
        );

        let reopened = store.reopen_terminated(&id, true).await.expect("reopen");
        assert_eq!(reopened.state, ResourceIntentState::Terminating);
        // The normal confirmed cleanup then completes it again.
        let done = store.mark_terminated(&id, true).await.expect("re-terminate");
        assert_eq!(done.state, ResourceIntentState::Terminated);
    }

    /// SQLite cannot wait out a deferred transaction's read-to-write upgrade
    /// when another connection already owns the writer slot. Teardown must make
    /// its branch-fencing write the first statement, wait for the active writer,
    /// and then complete without surfacing SQLITE_BUSY.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mark_terminating_waits_for_concurrent_sqlite_writer() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create resource contention log directory");
        let log = log_dir.join(format!(
            "mark-terminating-writer-contention-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log,
            "test=mark_terminating_waits_for_concurrent_sqlite_writer\n",
        )
        .expect("initialize resource contention log");
        let _failure_log = FailureLog(log.clone());

        let temp = tempfile::tempdir().expect("create resource contention database directory");
        let url = format!(
            "sqlite:{}",
            temp.path().join("resource-intents.sqlite").display()
        );
        let first_db = Database::open(&url, &PoolConfig::default()).await.expect("open first db");
        let second_db = Database::open(&url, &PoolConfig::default()).await.expect("open second db");
        let blocker_store = ResourceIntentStore::new(first_db.pool());
        let target_store = ResourceIntentStore::new(second_db.pool());
        blocker_store
            .ensure_branch("writer-blocker")
            .await
            .expect("create blocker branch");
        target_store
            .ensure_branch("teardown-target")
            .await
            .expect("create target branch");
        let target = target_store
            .commit_intent(&plan("teardown-target", "teardown-target-token"))
            .await
            .expect("create target intent");

        let (writer_locked_tx, writer_locked_rx) = tokio::sync::oneshot::channel();
        let (release_writer_tx, release_writer_rx) = tokio::sync::oneshot::channel();
        let blocker = tokio::spawn(async move {
            blocker_store
                .provision_fenced(
                    &plan("writer-blocker", "writer-blocker-token"),
                    move |_intent| async move {
                        writer_locked_tx.send(()).map_err(|_| {
                            Error::generic("contention test did not observe writer lock")
                        })?;
                        release_writer_rx.await.map_err(|_| {
                            Error::generic("contention test writer release was dropped")
                        })?;
                        Ok(((), "writer-blocker-identity".to_owned()))
                    },
                )
                .await
        });
        writer_locked_rx.await.expect("blocker acquired SQLite writer slot");

        let target_id = target.id.clone();
        let mut transition =
            tokio::spawn(async move { target_store.mark_terminating(&target_id).await });
        let premature =
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut transition).await;
        if let Ok(result) = premature {
            let _ = release_writer_tx.send(());
            let blocker_result = blocker.await.expect("join writer blocker");
            let transition_result = result.expect("join premature teardown transition");
            panic!(
                "teardown returned before the concurrent writer released its lock: \
                 transition={transition_result:?} blocker={blocker_result:?}; log={}",
                log.display()
            );
        }

        release_writer_tx.send(()).expect("release SQLite writer slot");
        blocker.await.expect("join writer blocker").expect("writer blocker completed");
        let transitioned = transition
            .await
            .expect("join teardown transition")
            .expect("teardown waited for concurrent writer");
        assert_eq!(
            transitioned.state,
            ResourceIntentState::Terminating,
            "teardown did not reach terminating after writer release; log={}",
            log.display()
        );
        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open contention log"),
            "result=waited-for-writer state={}",
            transitioned.state.as_db_str()
        )
        .expect("record contention result");
    }

    /// Branch-before-resource: committing an intent for an unknown branch fails.
    #[tokio::test]
    async fn test_intent_requires_branch_first() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());

        let err = store
            .commit_intent(&plan("no-such-branch", "tok-x"))
            .await
            .expect_err("intent for a missing branch must fail");
        assert!(
            err.to_string().contains("does not exist"),
            "unexpected error: {err}"
        );

        // After committing the branch, the same intent succeeds.
        store.ensure_branch("no-such-branch").await.expect("ensure branch");
        store
            .commit_intent(&plan("no-such-branch", "tok-x"))
            .await
            .expect("intent succeeds once the branch exists");
    }

    /// M5: `list_branches` returns every ownership root with its created/last-seen
    /// timestamps (the input for `ah branch list`'s age/abandonment flagging).
    #[tokio::test]
    async fn test_list_branches_returns_all_ownership_roots() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-1").await.expect("ensure 1");
        store.ensure_branch("branch-2").await.expect("ensure 2");

        let branches = store.list_branches().await.expect("list branches");
        let ids: Vec<&str> = branches.iter().map(|b| b.id.as_str()).collect();
        assert!(ids.contains(&"branch-1"));
        assert!(ids.contains(&"branch-2"));
        assert_eq!(branches.len(), 2);
        // Every row carries non-empty RFC-3339 timestamps.
        for b in &branches {
            assert!(!b.created_at.is_empty());
            assert!(!b.last_seen.is_empty());
        }
    }

    #[tokio::test]
    async fn owner_heartbeat_fences_termination_and_late_identity_writeback() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time after epoch")
            .as_nanos();
        let log = log_dir.join(format!(
            "owner-heartbeat-fences-termination-{}-{nanos}.log",
            std::process::id()
        ));
        std::fs::write(&log, "heartbeat CAS and late R2 writeback fencing\n")
            .expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-race").await.expect("ensure branch");
        let intent = store
            .provision(&plan("branch-race", "tok-race"), |_i| async {
                Ok("zfs-clone-race".to_string())
            })
            .await
            .expect("provision");
        let observed = store
            .branch_last_seen("branch-race")
            .await
            .expect("read heartbeat")
            .expect("heartbeat root");
        assert!(
            store
                .heartbeat_branch_if_intent_active(&intent.id, "branch-race")
                .await
                .expect("refresh active heartbeat")
        );

        let fenced = store
            .mark_terminating_if_owner_unchanged(&intent.id, "branch-race", &observed)
            .await
            .expect("conditional termination");
        assert!(
            fenced.is_none(),
            "a changed heartbeat must fence teardown; log={} size={} bytes",
            log.display(),
            std::fs::metadata(&log).expect("log metadata").len()
        );
        let current = store.get(&intent.id).await.expect("read intent").expect("intent");
        assert_eq!(current.state, ResourceIntentState::Running);

        let current_heartbeat = store
            .branch_last_seen("branch-race")
            .await
            .expect("read current heartbeat")
            .expect("current heartbeat root");
        let terminating = store
            .mark_terminating_if_owner_unchanged(&intent.id, "branch-race", &current_heartbeat)
            .await
            .expect("matching conditional termination")
            .expect("termination authorized");
        assert_eq!(terminating.state, ResourceIntentState::Terminating);
        assert!(
            !store
                .heartbeat_branch_if_intent_active(&intent.id, "branch-race")
                .await
                .expect("heartbeat after termination"),
            "teardown must fence a late heartbeat; log={} size={} bytes",
            log.display(),
            std::fs::metadata(&log).expect("log metadata").len()
        );
        assert!(
            store.record_identity(&intent.id, "replacement").await.is_err(),
            "late allocation completion must not revive teardown; log={} size={} bytes",
            log.display(),
            std::fs::metadata(&log).expect("log metadata").len()
        );
        let terminal = store
            .mark_terminated(&intent.id, true)
            .await
            .expect("confirmed terminal transition");
        assert_eq!(terminal.state, ResourceIntentState::Terminated);
        assert!(
            store.mark_terminating(&intent.id).await.is_err(),
            "stale cleanup must not revive terminal intent; log={}",
            log.display()
        );
        assert!(
            store.mark_failed(&intent.id).await.is_err(),
            "failure writeback must not replace terminal state; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent.id).await.expect("read terminal").expect("intent").state,
            ResourceIntentState::Terminated,
            "terminal state must be monotonic; log={}",
            log.display()
        );
        use std::io::Write as _;
        let mut output = std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .expect("open full-output log");
        writeln!(
            output,
            "heartbeat_before_delete=fenced-delete heartbeat_after_delete=rejected state={:?} late_identity=rejected terminal_revival=rejected",
            terminal.state
        )
        .expect("append outcomes");
    }

    #[tokio::test]
    async fn failed_intent_retry_can_complete_r2_without_reviving_teardown() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "failed-intent-r2-retry-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log, "failed intent retry R2 transition\n").expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-retry").await.expect("ensure branch");
        let intent = store
            .commit_intent(&plan("branch-retry", "tok-retry"))
            .await
            .expect("commit intent");
        store.mark_failed(&intent.id).await.expect("release failed attempt");

        let retried = store
            .provision(&plan("branch-retry", "tok-retry"), |_intent| async {
                Ok("zfs-clone-retry".to_string())
            })
            .await
            .expect("retry failed intent");
        assert_eq!(
            retried.state,
            ResourceIntentState::Running,
            "retry must complete R2; log={}",
            log.display()
        );
        assert_eq!(
            retried.resource_identity.as_deref(),
            Some("zfs-clone-retry"),
            "retry must preserve exact identity; log={}",
            log.display()
        );

        let terminating = store.mark_terminating(&retried.id).await.expect("terminate retry");
        assert_eq!(terminating.state, ResourceIntentState::Terminating);
        assert!(
            store.record_identity(&retried.id, "zfs-clone-retry").await.is_err(),
            "late R2 must not revive teardown; log={}",
            log.display()
        );
        use std::io::Write as _;
        let mut output = std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .expect("open full-output log");
        writeln!(
            output,
            "retry_state={:?} identity={:?} late_r2=rejected",
            retried.state, retried.resource_identity
        )
        .expect("append outcomes");
    }

    #[tokio::test]
    async fn terminating_intent_retry_never_reenters_allocation() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "terminating-intent-allocation-fence-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log, "terminating and terminal retry allocation fence\n")
            .expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let plan = plan("branch-teardown", "tok-teardown");
        store.ensure_branch(&plan.branch_id).await.expect("ensure branch");
        let intent = store.commit_intent(&plan).await.expect("commit creating intent");
        store.mark_terminating(&intent.id).await.expect("begin teardown");
        let allocations = Arc::new(AtomicUsize::new(0));

        let first_count = Arc::clone(&allocations);
        let terminating_retry = store
            .provision(&plan, move |_intent| async move {
                first_count.fetch_add(1, Ordering::SeqCst);
                Ok("must-not-allocate".to_string())
            })
            .await;
        assert!(
            terminating_retry.is_err(),
            "terminating retry must fail closed; log={}",
            log.display()
        );
        assert_eq!(
            allocations.load(Ordering::SeqCst),
            0,
            "log={}",
            log.display()
        );
        assert!(
            !store
                .heartbeat_branch_if_intent_active(&intent.id, &plan.branch_id)
                .await
                .expect("heartbeat after explicit termination"),
            "explicit termination must fence late owner heartbeat; log={}",
            log.display()
        );

        store.mark_terminated(&intent.id, true).await.expect("confirm terminal");
        let terminal_count = Arc::clone(&allocations);
        let terminal_retry = store
            .provision(&plan, move |_intent| async move {
                terminal_count.fetch_add(1, Ordering::SeqCst);
                Ok("must-not-allocate".to_string())
            })
            .await;
        assert!(terminal_retry.is_err(), "terminal retry must fail closed");
        assert_eq!(
            allocations.load(Ordering::SeqCst),
            0,
            "log={}",
            log.display()
        );

        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open allocation-fence log"),
            "terminating_retry=rejected terminal_retry=rejected allocations=0 heartbeat_after_termination=rejected"
        )
        .expect("append allocation-fence evidence");
    }

    #[tokio::test]
    async fn zfs_allocation_fence_serializes_cleanup_before_terminal() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "zfs-allocation-cleanup-serialization-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log, "fenced allocation versus concurrent cleanup\n")
            .expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let plan = plan("branch-fenced-allocation", "tok-fenced-allocation");
        store.ensure_branch(&plan.branch_id).await.expect("ensure branch");
        let committed = store.commit_intent(&plan).await.expect("commit R1 intent");

        let (allocation_entered_tx, allocation_entered_rx) = tokio::sync::oneshot::channel();
        let (release_allocation_tx, release_allocation_rx) = tokio::sync::oneshot::channel();
        let allocation_store = store.clone();
        let allocation_plan = plan.clone();
        let allocation = tokio::spawn(async move {
            allocation_store
                .provision_fenced(&allocation_plan, move |_intent| async move {
                    allocation_entered_tx
                        .send(())
                        .map_err(|_| Error::generic("allocation-entry observer dropped"))?;
                    release_allocation_rx
                        .await
                        .map_err(|_| Error::generic("allocation release sender dropped"))?;
                    Ok(((), "tank/ah-fenced-allocation".to_string()))
                })
                .await
        });
        allocation_entered_rx.await.expect("allocator entered external boundary");

        let termination_store = store.clone();
        let intent_id = committed.id.clone();
        let mut termination =
            tokio::spawn(async move { termination_store.mark_terminating(&intent_id).await });
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut termination)
                .await
                .is_err(),
            "cleanup must remain fenced while allocation and R2 are incomplete; log={}",
            log.display()
        );

        release_allocation_tx.send(()).expect("release allocator");
        let (_, running) = allocation.await.expect("allocation task join").expect("fenced R2");
        assert_eq!(
            running.state,
            ResourceIntentState::Running,
            "log={}",
            log.display()
        );
        assert_eq!(
            running.resource_identity.as_deref(),
            Some("tank/ah-fenced-allocation"),
            "log={}",
            log.display()
        );

        let terminating = termination.await.expect("termination task join").expect("terminate");
        assert_eq!(
            terminating.state,
            ResourceIntentState::Terminating,
            "cleanup may proceed only after fenced R2; log={}",
            log.display()
        );

        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open serialization log"),
            "allocation_while_locked=running exact_identity=tank/ah-fenced-allocation cleanup_after_r2=terminating"
        )
        .expect("append serialization evidence");
    }

    #[tokio::test]
    async fn zfs_renewal_fence_holds_no_database_lock_across_provider_operation() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "zfs-renewal-termination-order-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log, "fenced lease renewal versus termination\n").expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let plan = plan("branch-fenced-renewal", "tok-fenced-renewal");
        store.ensure_branch(&plan.branch_id).await.expect("ensure branch");
        let intent = store
            .provision(&plan, |_intent| async {
                Ok("tank/ah-fenced-renewal".to_string())
            })
            .await
            .expect("seed running intent");
        let observed = store
            .branch_last_seen(&plan.branch_id)
            .await
            .expect("read branch heartbeat")
            .expect("branch heartbeat");

        let (renewal_entered_tx, renewal_entered_rx) = tokio::sync::oneshot::channel();
        let (release_renewal_tx, release_renewal_rx) = tokio::sync::oneshot::channel();
        let renewal_store = store.clone();
        let renewal_intent_id = intent.id.clone();
        let renewal_branch_id = plan.branch_id.clone();
        let renewal_observed = observed.clone();
        let renewal = tokio::spawn(async move {
            renewal_store
                .renew_if_intent_active_fenced(
                    &renewal_intent_id,
                    &renewal_branch_id,
                    &renewal_observed,
                    move || async move {
                        renewal_entered_tx
                            .send(())
                            .map_err(|_| Error::generic("renewal-entry observer dropped"))?;
                        release_renewal_rx
                            .await
                            .map_err(|_| Error::generic("renewal release sender dropped"))?;
                        Ok("renewed")
                    },
                )
                .await
        });
        renewal_entered_rx.await.expect("renewal entered external boundary");

        let termination_store = store.clone();
        let termination_intent_id = intent.id.clone();
        let termination = tokio::spawn(async move {
            termination_store.mark_terminating(&termination_intent_id).await
        });
        let terminating = tokio::time::timeout(std::time::Duration::from_secs(1), termination)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "termination was blocked by an external renewal operation; log={}",
                    log.display()
                )
            })
            .expect("termination task join")
            .expect("terminate during renewal");
        assert_eq!(
            terminating.state,
            ResourceIntentState::Terminating,
            "log={}",
            log.display()
        );

        release_renewal_tx.send(()).expect("release renewal");
        assert_eq!(
            renewal.await.expect("renewal task join").expect("renewal result"),
            None,
            "the post-operation fence must report concurrently lost authority; log={}",
            log.display()
        );

        let late_calls = Arc::new(AtomicUsize::new(0));
        let late_calls_out = Arc::clone(&late_calls);
        let late = store
            .renew_if_intent_active_fenced(
                &intent.id,
                &plan.branch_id,
                &observed,
                move || async move {
                    late_calls_out.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect("late renewal fence");
        assert!(
            late.is_none(),
            "termination winner must reject late renewal; log={}",
            log.display()
        );
        assert_eq!(
            late_calls.load(Ordering::SeqCst),
            0,
            "log={}",
            log.display()
        );

        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open renewal-order log"),
            "provider_renewal_blocked=true termination_unblocked=true post_fence=lost late_renewal=rejected"
        )
        .expect("append renewal-order evidence");
    }

    #[tokio::test]
    async fn zfs_renewal_fence_accepts_a_newer_healthy_owner_heartbeat() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "zfs-renewal-newer-heartbeat-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log,
            "new owner heartbeat while renewal is being prepared\n",
        )
        .expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let plan = plan("branch-renewal-progress", "tok-renewal-progress");
        store.ensure_branch(&plan.branch_id).await.expect("ensure branch");
        let intent = store
            .provision(&plan, |_intent| async {
                Ok("tank/ah-renewal-progress".to_string())
            })
            .await
            .expect("seed running intent");
        let observed = store
            .branch_last_seen(&plan.branch_id)
            .await
            .expect("read branch heartbeat")
            .expect("branch heartbeat");
        assert!(
            store
                .heartbeat_branch_if_intent_active(&intent.id, &plan.branch_id)
                .await
                .expect("advance owner heartbeat")
        );
        let current = store
            .branch_last_seen(&plan.branch_id)
            .await
            .expect("read advanced heartbeat")
            .expect("advanced heartbeat");
        assert_ne!(observed, current, "fixture must advance the heartbeat");

        let renewal_calls = Arc::new(AtomicUsize::new(0));
        let renewal_calls_out = Arc::clone(&renewal_calls);
        let renewed = store
            .renew_if_intent_active_fenced(
                &intent.id,
                &plan.branch_id,
                &observed,
                move || async move {
                    renewal_calls_out.fetch_add(1, Ordering::SeqCst);
                    Ok("renewed-after-progress")
                },
            )
            .await
            .expect("renewal fence");
        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open renewal-progress log"),
            "observed={observed}\ncurrent={current}\nrenewed={renewed:?}\ncalls={}",
            renewal_calls.load(Ordering::SeqCst)
        )
        .expect("append renewal-progress evidence");
        assert_eq!(
            renewed,
            Some("renewed-after-progress"),
            "a newer heartbeat is positive owner-liveness evidence; log={}",
            log.display()
        );
        assert_eq!(
            renewal_calls.load(Ordering::SeqCst),
            1,
            "newer healthy heartbeats must not starve substrate renewal; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_renewal_fence_keeps_creating_candidate_alive_until_termination() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "zfs-creating-candidate-renewal-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log,
            "creating candidate renewal remains fenced by exact intent authority\n",
        )
        .expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let plan = plan("branch-creating-renewal", "tok-creating-renewal");
        store.ensure_branch(&plan.branch_id).await.expect("ensure branch");
        let intent = store.commit_intent(&plan).await.expect("commit creating candidate");
        assert_eq!(
            intent.state,
            ResourceIntentState::Creating,
            "log={}",
            log.display()
        );
        let observed = store
            .branch_last_seen(&plan.branch_id)
            .await
            .expect("read branch heartbeat")
            .expect("branch heartbeat");

        let renewal_calls = Arc::new(AtomicUsize::new(0));
        let renewal_calls_out = Arc::clone(&renewal_calls);
        let renewed = store
            .renew_if_intent_active_fenced(
                &intent.id,
                &plan.branch_id,
                &observed,
                move || async move {
                    renewal_calls_out.fetch_add(1, Ordering::SeqCst);
                    Ok("creating-renewed")
                },
            )
            .await
            .expect("renew creating candidate");
        assert_eq!(renewed, Some("creating-renewed"), "log={}", log.display());
        assert_eq!(
            renewal_calls.load(Ordering::SeqCst),
            1,
            "log={}",
            log.display()
        );
        assert!(
            store
                .heartbeat_branch_if_intent_active(&intent.id, &plan.branch_id)
                .await
                .expect("heartbeat creating candidate"),
            "creating candidate must retain live-builder authority; log={}",
            log.display()
        );

        store.mark_terminating(&intent.id).await.expect("terminate candidate");
        let late_calls = Arc::new(AtomicUsize::new(0));
        let late_calls_out = Arc::clone(&late_calls);
        let late = store
            .renew_if_intent_active_fenced(
                &intent.id,
                &plan.branch_id,
                &observed,
                move || async move {
                    late_calls_out.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect("fence late candidate renewal");
        assert!(
            late.is_none(),
            "terminating candidate must reject renewal; log={}",
            log.display()
        );
        assert_eq!(
            late_calls.load(Ordering::SeqCst),
            0,
            "log={}",
            log.display()
        );
        assert!(
            !store
                .heartbeat_branch_if_intent_active(&intent.id, &plan.branch_id)
                .await
                .expect("fence late candidate heartbeat"),
            "terminating candidate must reject heartbeat; log={}",
            log.display()
        );

        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open candidate-renewal log"),
            "creating_renewal=accepted terminating_renewal=rejected terminating_heartbeat=rejected"
        )
        .expect("append candidate-renewal evidence");
    }

    #[tokio::test]
    async fn idempotent_retry_rejects_any_resource_plan_drift_before_allocation() {
        let log_dir = std::path::PathBuf::from("target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create log directory");
        let log = log_dir.join(format!(
            "resource-plan-drift-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log, "idempotent resource plan drift rejection\n").expect("write test log");
        let _failure_log = FailureLog(log.clone());

        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("branch-stable").await.expect("stable branch");
        store.ensure_branch("branch-other").await.expect("other branch");
        let original = plan("branch-stable", "tok-stable");
        store.commit_intent(&original).await.expect("commit original plan");

        let variants = [
            ResourceIntentPlan {
                branch_id: "branch-other".to_string(),
                ..original.clone()
            },
            ResourceIntentPlan {
                provider: ResourceProvider::Devcontainer,
                ..original.clone()
            },
            ResourceIntentPlan {
                resource_kind: "other-kind".to_string(),
                ..original.clone()
            },
            ResourceIntentPlan {
                planned_name: "different-clone".to_string(),
                ..original.clone()
            },
        ];
        for variant in variants {
            let error =
                store.commit_intent(&variant).await.expect_err("plan drift must fail closed");
            assert!(
                error.to_string().contains("bound to a different resource plan"),
                "unexpected plan-drift error: {error}; log={}",
                log.display()
            );
        }
        assert_eq!(
            store.list_for_branch("branch-stable").await.expect("list intents").len(),
            1,
            "plan drift must not create another intent; log={}",
            log.display()
        );
        use std::io::Write as _;
        let mut output = std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .expect("open full-output log");
        writeln!(output, "rejected_drift_variants=4 durable_intents=1").expect("append outcomes");
    }

    async fn owner_of(db: &Database, intent_id: &str) -> Option<String> {
        sqlx::query_scalar("SELECT owner_org_id FROM resource_intents WHERE id = ?")
            .bind(intent_id)
            .fetch_one(db.pool())
            .await
            .expect("read the stored owner")
    }

    /// Every branch as `(id, owner_org_id)`, ordered by id.
    async fn branch_owners(db: &Database) -> Vec<(String, Option<String>)> {
        sqlx::query_as("SELECT id, owner_org_id FROM resource_branches ORDER BY id")
            .fetch_all(db.pool())
            .await
            .expect("read branch owners")
    }

    /// Every branch as `(id, last_seen)`, ordered by id.
    async fn branch_last_seen(db: &Database) -> Vec<(String, String)> {
        sqlx::query_as("SELECT id, last_seen FROM resource_branches ORDER BY id")
            .fetch_all(db.pool())
            .await
            .expect("read branch heartbeats")
    }

    /// The hosted (tenant) view of the ledger on SQLite, where there is no
    /// row security: every row it writes carries its organization, and every
    /// statement names that owner, so it never reads or advances another
    /// organization's intent or a NULL-owner local one. The deployment-wide
    /// plain-pool store (the local reconciler's view) still sees every row.
    #[tokio::test]
    async fn tenant_store_stamps_its_owner_and_only_touches_its_own_intents() {
        let db = Database::open_in_memory().await.expect("open db");
        let org_b = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES (?, 'b', ?, 'active')")
            .bind(&org_b)
            .bind(format!("org-b-{org_b}"))
            .execute(db.pool())
            .await
            .expect("seed org B");
        let tenant_a = TenantContext::default();
        let tenant_b = TenantContext::new(TenantId::new(org_b.clone()).expect("org B id"));
        let store_a = TenantResourceIntentStore::new(&db, &tenant_a);
        let store_b = TenantResourceIntentStore::new(&db, &tenant_b);
        let local = ResourceIntentStore::new(db.pool());

        local.ensure_branch("local-branch").await.expect("local branch");
        let local_intent = local
            .commit_intent(&plan("local-branch", "tok-local"))
            .await
            .expect("local intent");
        assert_eq!(owner_of(&db, &local_intent.id).await, None);

        store_a.ensure_branch("branch-a").await.expect("branch A");
        let created = Arc::new(AtomicUsize::new(0));
        let counter = created.clone();
        let intent = store_a
            .provision(&plan("branch-a", "tok-a"), move |_intent| async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok("identity-a".to_string())
            })
            .await
            .expect("provision for org A");
        assert_eq!(intent.state, ResourceIntentState::Running);
        assert_eq!(intent.resource_identity.as_deref(), Some("identity-a"));
        assert_eq!(
            owner_of(&db, &intent.id).await.as_deref(),
            Some(tenant_a.org_id().as_str()),
            "a tenant write must record its organization as the owner"
        );
        let replayed = store_a
            .provision(&plan("branch-a", "tok-a"), |_intent| async {
                panic!("an idempotent re-issue must not allocate again")
            })
            .await
            .expect("replay for org A");
        assert_eq!(
            (replayed.id.as_str(), created.load(Ordering::SeqCst)),
            (intent.id.as_str(), 1)
        );

        // Org B sees and advances nothing of org A's.
        assert_eq!(store_b.get(&intent.id).await.expect("B get"), None);
        assert!(store_b.list_active(ResourceProvider::Zfs).await.expect("B list").is_empty());
        assert_eq!(
            store_a.list_active(ResourceProvider::Zfs).await.expect("A list"),
            vec![intent.clone()]
        );
        assert!(store_b.mark_terminating(&intent.id).await.is_err());
        assert!(store_b.mark_terminated(&intent.id, true).await.is_err());
        assert!(store_b.record_identity(&intent.id, "identity-a").await.is_err());
        store_b.ensure_branch("branch-b").await.expect("branch B");
        let stolen = store_b
            .commit_intent(&plan("branch-b", "tok-a"))
            .await
            .expect_err("org B must not bind org A's token");
        assert!(
            stolen.to_string().contains("another owner"),
            "unexpected error: {stolen}"
        );

        // Branch ownership roots: a tenant branch carries its organization,
        // the local one none, and no organization adopts, refreshes or
        // attaches an intent to a branch it does not own.
        let org_a = tenant_a.org_id().as_str().to_string();
        let expected_owners = vec![
            ("branch-a".to_string(), Some(org_a.clone())),
            ("branch-b".to_string(), Some(org_b.clone())),
            ("local-branch".to_string(), None),
        ];
        assert_eq!(branch_owners(&db).await, expected_owners);
        let seen_before = branch_last_seen(&db).await;
        for (store, branch) in [(&store_b, "branch-a"), (&store_a, "local-branch")] {
            let adopted = store.ensure_branch(branch).await.expect_err("never adopt a branch");
            assert!(
                adopted.to_string().contains("belongs to another owner"),
                "unexpected error: {adopted}"
            );
        }
        let attached = store_b
            .commit_intent(&plan("branch-a", "tok-b-on-a"))
            .await
            .expect_err("org B must not attach an intent to org A's branch");
        assert!(
            attached.to_string().contains("does not exist"),
            "unexpected error: {attached}"
        );
        assert!(
            store_a.commit_intent(&plan("local-branch", "tok-a-on-local")).await.is_err(),
            "org A must not attach an intent to the local NULL-owner branch"
        );
        assert_eq!(
            branch_last_seen(&db).await,
            seen_before,
            "a refused ensure must not refresh another owner's branch"
        );
        assert_eq!(branch_owners(&db).await, expected_owners);
        assert_eq!(
            local.get_by_token("tok-b-on-a").await.expect("token lookup"),
            None,
            "no intent may be committed on another owner's branch"
        );
        store_a.ensure_branch("branch-a").await.expect("org A refreshes its own branch");
        // The deployment-wide view still refreshes any branch and never
        // changes its owner.
        local.ensure_branch("branch-a").await.expect("local refresh");
        assert_eq!(branch_owners(&db).await, expected_owners);

        // The NULL-owner local row is invisible to the tenant view.
        assert_eq!(
            store_a.get(&local_intent.id).await.expect("A get local"),
            None
        );
        assert!(store_a.mark_terminating(&local_intent.id).await.is_err());
        let local_token = store_a
            .commit_intent(&plan("branch-a", "tok-local"))
            .await
            .expect_err("a NULL-owner token is not the tenant's");
        assert!(local_token.to_string().contains("another owner"));

        // Branch-before-resource and plan checks are unchanged.
        let missing = store_a
            .commit_intent(&plan("missing-branch", "tok-missing"))
            .await
            .expect_err("missing branch");
        assert!(missing.to_string().contains("does not exist"), "{missing}");
        let mut changed = plan("branch-a", "tok-a");
        changed.planned_name = "tank/other".to_string();
        let changed = store_a.commit_intent(&changed).await.expect_err("changed plan");
        assert!(
            changed.to_string().contains("different resource plan"),
            "{changed}"
        );

        // Confirm-before-terminal for the owner.
        assert!(store_a.mark_terminated(&intent.id, true).await.is_err());
        let terminating = store_a.mark_terminating(&intent.id).await.expect("terminating");
        assert_eq!(terminating.state, ResourceIntentState::Terminating);
        assert!(store_a.mark_terminated(&intent.id, false).await.is_err());
        let terminated = store_a.mark_terminated(&intent.id, true).await.expect("terminated");
        assert_eq!(terminated.state, ResourceIntentState::Terminated);

        // The deployment-wide view is unchanged: it still sees every row.
        assert_eq!(
            local.get(&intent.id).await.expect("local get").map(|intent| intent.state),
            Some(ResourceIntentState::Terminated)
        );
        assert_eq!(
            local.list_active(ResourceProvider::Zfs).await.expect("local list"),
            vec![local_intent]
        );
    }

    /// Each tenant-store write is its transaction's first statement, so on
    /// SQLite it waits on `busy_timeout` behind a concurrent writer instead of
    /// failing a deferred read-to-write upgrade with `database is locked`.
    #[tokio::test]
    async fn tenant_store_writes_wait_for_a_concurrent_sqlite_writer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("tenant-writer-race.log");
        let _failure_log = FailureLog(log_path.clone());
        let db = Database::open(
            &format!("sqlite:{}", dir.path().join("state.db").display()),
            &PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        let store = TenantResourceIntentStore::new(&db, &TenantContext::default());
        store.ensure_branch("branch-w").await.expect("ensure branch");
        let mut outcomes = Vec::new();

        for step in ["commit_intent", "mark_terminating"] {
            let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut *blocker)
                .await
                .expect("acquire SQLite writer lock");
            sqlx::query("UPDATE resource_branches SET last_seen = last_seen WHERE id = 'branch-w'")
                .execute(&mut *blocker)
                .await
                .expect("stage concurrent branch write");
            let operation = async {
                match step {
                    "commit_intent" => store.commit_intent(&plan("branch-w", "tok-w")).await,
                    _ => {
                        let intent = store
                            .list_active(ResourceProvider::Zfs)
                            .await?
                            .into_iter()
                            .next()
                            .ok_or_else(|| Error::generic("committed intent missing"))?;
                        store.mark_terminating(&intent.id).await
                    }
                }
            };
            let release_writer = async {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                sqlx::query("COMMIT").execute(&mut *blocker).await.expect("commit writer");
            };
            let (outcome, ()) = tokio::join!(operation, release_writer);
            drop(blocker);
            outcomes.push(format!(
                "{step}: {:?}",
                outcome.as_ref().map(|intent| intent.state).map_err(ToString::to_string)
            ));
        }
        std::fs::write(&log_path, outcomes.join("\n")).expect("write log");
        assert_eq!(
            outcomes,
            vec![
                "commit_intent: Ok(Creating)".to_string(),
                "mark_terminating: Ok(Terminating)".to_string(),
            ],
            "tenant-store writes must wait for the concurrent writer"
        );
    }
}
