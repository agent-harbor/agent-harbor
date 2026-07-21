// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local resource-intent ledger — Task-Resource-Management M1 (R1/R2
//! write-ahead).
//!
//! This is the durable local realization of R1 and R2 from
//! [`specs/Public/Task-Resource-Management.md`] §2:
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

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;
use crate::{Error, Result};

/// The provider that owns a class of resource on one substrate.
///
/// Stored as a stable lowercase tag; unknown tags read back from the database
/// are surfaced as an error rather than silently remapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceProvider {
    /// AgentFS on macOS FSKit (disk-image attachments, livefsd mount
    /// registrations, `fskitd` pins).
    AgentfsFskit,
    /// ZFS / Btrfs snapshots and clones.
    Zfs,
    /// AgentFS over FUSE.
    AgentfsFuse,
    /// A logical AgentFS branch (`<mount>/branches/<id>`), created over the
    /// control transport. This is a **distinct** bucket from the FSKit/FUSE
    /// substrate providers on purpose (Task-Resource-Management M16): a logical
    /// branch has its own control-protocol inventory
    /// ([`AgentFsBranchProvider`](../../ah_fs_snapshots/resource_provider/agentfs_branch/struct.AgentFsBranchProvider.html)),
    /// so its obligation must never be scoped to (and falsely discharged by) the
    /// path-based FSKit/FUSE inventory that cannot see it.
    AgentfsBranch,
    /// A devcontainer runtime.
    Devcontainer,
    /// A cloud VM / instance adapter.
    Cloud,
}

impl ResourceProvider {
    /// Return the stable database tag for this provider.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::AgentfsFskit => "agentfs-fskit",
            Self::Zfs => "zfs",
            Self::AgentfsFuse => "agentfs-fuse",
            Self::AgentfsBranch => "agentfs-branch",
            Self::Devcontainer => "devcontainer",
            Self::Cloud => "cloud",
        }
    }

    fn from_db_str(value: &str) -> Result<Self> {
        match value {
            "agentfs-fskit" => Ok(Self::AgentfsFskit),
            "zfs" => Ok(Self::Zfs),
            "agentfs-fuse" => Ok(Self::AgentfsFuse),
            "agentfs-branch" => Ok(Self::AgentfsBranch),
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
}

impl ResourceIntentStore {
    /// Create a new store over the given pool.
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Commit the branch (ownership root) row if it does not already exist.
    ///
    /// This is idempotent, and MUST be called before the branch's first
    /// resource intent (branch-before-resource). Re-calling it for an existing
    /// branch refreshes `last_seen` without disturbing `created_at`.
    pub async fn ensure_branch(&self, branch_id: &str) -> Result<()> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            r#"
            INSERT INTO resource_branches (id, created_at, last_seen)
            VALUES (?, ?, ?)
            ON CONFLICT (id) DO UPDATE SET last_seen = excluded.last_seen
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(branch_id)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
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
        self.get_by_token(&plan.idempotency_token)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after commit"))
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
            "#,
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(identity)
            .bind(&now)
            .bind(intent_id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::generic(format!(
                "cannot record identity: no resource intent '{intent_id}'"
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

        // Idempotency: a prior provision already recorded the identity, so the
        // resource exists; do not create a second one.
        if intent.has_identity() {
            return Ok(intent);
        }

        // Allocation side effect runs strictly AFTER the durable intent commit.
        let identity = create(intent.clone()).await?;

        // R2: record the association as soon as it is known.
        self.record_identity(&intent.id, &identity).await
    }

    /// Request deletion: advance the intent to `terminating`. The resource is
    /// not yet confirmed gone; the terminal write happens in
    /// [`mark_terminated`](Self::mark_terminated).
    pub async fn mark_terminating(&self, intent_id: &str) -> Result<ResourceIntent> {
        self.set_state(intent_id, ResourceIntentState::Terminating).await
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

    async fn set_state(
        &self,
        intent_id: &str,
        state: ResourceIntentState,
    ) -> Result<ResourceIntent> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            "UPDATE resource_intents SET state = ?, last_seen = ? WHERE id = ?",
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
                "cannot update state: no resource intent '{intent_id}'"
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
    use crate::Database;
    use crate::connection::PoolConfig;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn plan(branch: &str, token: &str) -> ResourceIntentPlan {
        ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: ResourceProvider::Zfs,
            resource_kind: "clone".to_string(),
            planned_name: format!("tank/ah-{branch}-{token}"),
            idempotency_token: token.to_string(),
        }
    }

    /// R1: an intent committed before allocation survives a crash injected
    /// between commit-intent and the provider create call. We commit the
    /// intent on an on-disk database, then simulate a crash (drop the process's
    /// DB handle WITHOUT ever running the allocation), reopen the database, and
    /// assert the durable `creating` row is still there with no identity.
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
}
