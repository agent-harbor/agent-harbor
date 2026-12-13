// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a persistent branch's working copy lives — the locator
//! `ah branch exec` / `ah branch enter` resolve a branch argument against.
//!
//! `specs/Composable-Branch-Agent-Workflow.md` gives `ah branch exec <BRANCH>`
//! and `ah branch enter <BRANCH>` a branch *handle* (an id or the `--name` the
//! branch was created with) and requires them to run a command in that branch's
//! working copy. A separate process created the branch, so the path has to come
//! from durable state — and none of the existing durable state holds it:
//!
//! - the resource-intent ledger ([`crate::ResourceIntentStore`]) records the
//!   cleanup *obligation*: which provider owns which substrate resource. That is
//!   a dataset/clone name, not a directory, and it is deliberately so — the
//!   ledger's job is that nothing leaks, not that anything is findable.
//! - for the ZFS provider the working-copy path is not even derivable from the
//!   identity: it is the clone's mountpoint joined with the *source* directory's
//!   path relative to its dataset mountpoint, and that relative path is
//!   persisted nowhere.
//! - git-worktree, Btrfs and in-place branches write no ledger row at all.
//!
//! So `ah branch create` records the locator here, for branches that are **not**
//! session-owned (an ephemeral workspace owned by a running `ah agent start` /
//! task executor is torn down by its owner and must not leave a row behind).
//!
//! This relation is a locator and nothing more. Cleanup authority stays with
//! `resource_intents`: a row here never keeps a resource alive, and its absence
//! never prevents a reclaim. `delete`/`rm` tombstone the row (`deleted_at`)
//! after the reclaim is confirmed, so a `--name` becomes reusable exactly when
//! the branch that held it is gone, and a stale handle reports "was deleted"
//! instead of silently resolving to a directory that no longer exists.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now;
use crate::dialect::portable;

/// The columns every read selects, in the order [`row_to_workspace`] expects.
const SELECT_COLUMNS: &str = "branch_id, name, exec_path, source_path, provider, working_copy, \
     cleanup_token, task_branch, created_at, last_entered_at, deleted_at, workspace_root, \
     parent_branch_id, created_by_session, binding, interpose_endpoint, interpose_branch_id";

/// One recorded branch working copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchWorkspace {
    /// The provider-agnostic branch id (`branch-<uuid>`), also exported as
    /// `AH_BRANCH_ID`.
    pub branch_id: String,
    /// The `--name` the branch was created with, if any.
    pub name: Option<String>,
    /// Absolute launch cwd in the provider's working copy. The branch view maps
    /// this cwd independently of the workspace root exported as `AH_BRANCH_PATH`.
    pub exec_path: String,
    /// Absolute source launch cwd. For a CoW-overlay branch this differs from
    /// `exec_path`; the view preserves its location below `workspace_root`.
    pub source_path: String,
    /// Absolute source workspace boundary resolved at creation; absent on legacy branches.
    pub workspace_root: Option<String>,
    /// The snapshot provider that created the working copy (`git`, `zfs`,
    /// `btrfs`, `agentharborfs`, `none`).
    pub provider: String,
    /// The working-copy isolation mode, as `ah branch create` emitted it
    /// (`isolated`, `cow-overlay`, `worktree`, `in_place`).
    pub working_copy: String,
    /// The provider-prefixed teardown handle, when the provider issued one.
    pub cleanup_token: Option<String>,
    /// The git branch `--task-id` created inside the working copy, if any.
    pub task_branch: Option<String>,
    /// RFC-3339 UTC timestamp the row was written.
    pub created_at: String,
    /// RFC-3339 UTC timestamp of the last `exec`/`enter`, if any.
    pub last_entered_at: Option<String>,
    /// RFC-3339 UTC timestamp the branch's resources were confirmed reclaimed.
    /// `Some` means the working copy no longer exists.
    pub deleted_at: Option<String>,
    /// The branch this one was created inside, its genesis parent
    /// (`specs/CLI/snapshot.md` § `ah branch create`, "Parent"). Kept after
    /// the parent is deleted.
    pub parent_branch_id: Option<String>,
    /// The session (`AH_SESSION_ID`) that created the branch, if one did.
    pub created_by_session: Option<String>,
    /// How a process enters the working copy, when a directory is not
    /// enough: [`BINDING_INTERPOSE`] for an AgentHarborFS interpose branch,
    /// which only processes bound to it through the interpose shim see.
    /// `None` for every other provider.
    pub binding: Option<String>,
    /// The AgentHarborFS daemon endpoint an interpose branch is served on
    /// (`AGENTHARBORFS_INTERPOSE_SOCKET` for the shim).
    pub interpose_endpoint: Option<String>,
    /// The daemon's own id of an interpose branch (`AGENTHARBORFS_BRANCH_ID`
    /// for the shim), distinct from the provider-agnostic `branch_id`.
    pub interpose_branch_id: Option<String>,
}

/// The [`BranchWorkspace::binding`] of an AgentHarborFS interpose branch.
pub const BINDING_INTERPOSE: &str = "interpose";

impl BranchWorkspace {
    /// The daemon endpoint and daemon branch id of an interpose branch, when
    /// the record names an interpose binding with both.
    pub fn interpose_binding(&self) -> Option<(&str, &str)> {
        if self.binding.as_deref() != Some(BINDING_INTERPOSE) {
            return None;
        }
        Some((
            self.interpose_endpoint.as_deref()?,
            self.interpose_branch_id.as_deref()?,
        ))
    }

    /// Whether this row still describes a working copy that should exist.
    pub fn is_live(&self) -> bool {
        self.deleted_at.is_none()
    }

    /// The handle to name this branch by in diagnostics: the name the user gave
    /// it, qualified by the id, or just the id when it is unnamed.
    pub fn label(&self) -> String {
        match &self.name {
            Some(name) => format!("{name} ({})", self.branch_id),
            None => self.branch_id.clone(),
        }
    }
}

/// A branch working copy to record. Borrowed so the caller can hand over the
/// fields of its `WorkspacePrepareOutput` without cloning them.
#[derive(Debug, Clone, Copy)]
pub struct NewBranchWorkspace<'a> {
    /// The minted branch id.
    pub branch_id: &'a str,
    /// The `--name`, if the user gave one.
    pub name: Option<&'a str>,
    /// Absolute working-copy path.
    pub exec_path: &'a str,
    /// Absolute source repository path.
    pub source_path: &'a str,
    /// Workspace boundary resolved at creation.
    pub workspace_root: Option<&'a str>,
    /// Snapshot provider.
    pub provider: &'a str,
    /// Working-copy isolation mode.
    pub working_copy: &'a str,
    /// Provider teardown handle, when there is one.
    pub cleanup_token: Option<&'a str>,
    /// The git task branch created inside the working copy, if any.
    pub task_branch: Option<&'a str>,
    /// The branch it was created inside, if any.
    pub parent_branch_id: Option<&'a str>,
    /// The session that created it, if any.
    pub created_by_session: Option<&'a str>,
    /// The interpose binding (daemon endpoint, daemon branch id) of an
    /// AgentHarborFS interpose branch; `None` for every other provider.
    pub interpose: Option<(&'a str, &'a str)>,
}

/// Store for recorded branch working copies over a borrowed pool.
#[derive(Clone)]
pub struct BranchWorkspaceStore<'a> {
    pool: &'a AnyPool,
}

fn row_to_workspace(row: &sqlx::any::AnyRow) -> Result<BranchWorkspace> {
    Ok(BranchWorkspace {
        branch_id: row.try_get("branch_id")?,
        name: row.try_get("name")?,
        exec_path: row.try_get("exec_path")?,
        source_path: row.try_get("source_path")?,
        workspace_root: row.try_get("workspace_root")?,
        provider: row.try_get("provider")?,
        working_copy: row.try_get("working_copy")?,
        cleanup_token: row.try_get("cleanup_token")?,
        task_branch: row.try_get("task_branch")?,
        created_at: row.try_get("created_at")?,
        last_entered_at: row.try_get("last_entered_at")?,
        deleted_at: row.try_get("deleted_at")?,
        parent_branch_id: row.try_get("parent_branch_id")?,
        created_by_session: row.try_get("created_by_session")?,
        binding: row.try_get("binding")?,
        interpose_endpoint: row.try_get("interpose_endpoint")?,
        interpose_branch_id: row.try_get("interpose_branch_id")?,
    })
}

/// Whether an `sqlx` error is a unique-constraint violation.
///
/// Matching the message covers both backends in one place: `sqlx-Any` does not
/// forward `DatabaseError::is_unique_violation` consistently, and the two
/// wordings differ ("UNIQUE constraint failed" on SQLite, "duplicate key value
/// violates unique constraint" on PostgreSQL). This mirrors
/// [`crate::scheduled_tasks`]'s helper, which exists for the same reason.
/// Shared with the other stores whose correctness rests on a unique index
/// (`task_wait_events`, `session_events`).
pub(crate) fn is_unique_violation(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(db) => {
            let message = db.message().to_ascii_lowercase();
            message.contains("unique constraint")
                || message.contains("unique violation")
                || message.contains("duplicate key")
        }
        _ => false,
    }
}

impl<'a> BranchWorkspaceStore<'a> {
    /// Create a store over the given pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record where a freshly created branch's working copy is.
    ///
    /// A duplicate live `name` fails naming the branch that already holds it,
    /// rather than shadowing it: the partial unique index makes that check
    /// race-safe, so two concurrent creates of the same name cannot both
    /// succeed and leave `ah branch exec <name>` ambiguous.
    pub async fn record(&self, new: &NewBranchWorkspace<'_>) -> Result<BranchWorkspace> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            "INSERT INTO branch_workspaces \
                (branch_id, name, exec_path, source_path, provider, working_copy, \
                 cleanup_token, task_branch, created_at, workspace_root, parent_branch_id, \
                 created_by_session, binding, interpose_endpoint, interpose_branch_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(new.branch_id)
            .bind(new.name)
            .bind(new.exec_path)
            .bind(new.source_path)
            .bind(new.provider)
            .bind(new.working_copy)
            .bind(new.cleanup_token)
            .bind(new.task_branch)
            .bind(&now)
            .bind(new.workspace_root)
            .bind(new.parent_branch_id)
            .bind(new.created_by_session)
            .bind(new.interpose.map(|_| BINDING_INTERPOSE))
            .bind(new.interpose.map(|(endpoint, _)| endpoint))
            .bind(new.interpose.map(|(_, branch)| branch))
            .execute(self.pool)
            .await;
        if let Err(error) = result {
            if is_unique_violation(&error) {
                if let Some(name) = new.name {
                    if let Some(holder) = self.find_live_by_name(name).await? {
                        return Err(crate::Error::generic(format!(
                            "branch name '{name}' is already used by {}",
                            holder.branch_id
                        )));
                    }
                }
            }
            return Err(error.into());
        }
        Ok(BranchWorkspace {
            branch_id: new.branch_id.to_string(),
            name: new.name.map(str::to_string),
            exec_path: new.exec_path.to_string(),
            source_path: new.source_path.to_string(),
            workspace_root: new.workspace_root.map(str::to_string),
            provider: new.provider.to_string(),
            working_copy: new.working_copy.to_string(),
            cleanup_token: new.cleanup_token.map(str::to_string),
            task_branch: new.task_branch.map(str::to_string),
            created_at: now,
            last_entered_at: None,
            deleted_at: None,
            parent_branch_id: new.parent_branch_id.map(str::to_string),
            created_by_session: new.created_by_session.map(str::to_string),
            binding: new.interpose.map(|_| BINDING_INTERPOSE.to_string()),
            interpose_endpoint: new.interpose.map(|(endpoint, _)| endpoint.to_string()),
            interpose_branch_id: new.interpose.map(|(_, branch)| branch.to_string()),
        })
    }

    /// The row for this branch id, tombstoned or not.
    ///
    /// Tombstones are included deliberately: "this branch was deleted at <ts>"
    /// is a better answer to `ah branch exec <id>` than "no such branch".
    pub async fn get(&self, branch_id: &str) -> Result<Option<BranchWorkspace>> {
        let sql = portable(
            self.pool,
            &format!("SELECT {SELECT_COLUMNS} FROM branch_workspaces WHERE branch_id = ?"),
        )
        .await?;
        let row = sqlx::query(&sql).bind(branch_id).fetch_optional(self.pool).await?;
        row.as_ref().map(row_to_workspace).transpose()
    }

    /// Every row that carries this name, newest first — live rows and
    /// tombstones alike, so a caller can tell "deleted" from "never existed"
    /// and can report an ambiguity if one somehow exists.
    pub async fn find_by_name(&self, name: &str) -> Result<Vec<BranchWorkspace>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM branch_workspaces WHERE name = ? \
                 ORDER BY created_at DESC, branch_id DESC"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(name).fetch_all(self.pool).await?;
        rows.iter().map(row_to_workspace).collect()
    }

    /// The single live row carrying this name, if any.
    pub async fn find_live_by_name(&self, name: &str) -> Result<Option<BranchWorkspace>> {
        Ok(self.find_by_name(name).await?.into_iter().find(BranchWorkspace::is_live))
    }

    /// Every branch whose working copy has not been reclaimed, oldest first.
    pub async fn list_live(&self) -> Result<Vec<BranchWorkspace>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM branch_workspaces WHERE deleted_at IS NULL \
                 ORDER BY created_at, branch_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter().map(row_to_workspace).collect()
    }

    /// Every tombstoned branch (`ah branch rm` ran: `deleted_at` is set),
    /// oldest first. A reclaimer reads it as its owner's decision that the
    /// branch's working copy is disposable (`ah gc zfs-snapshots
    /// --include-branch-clones`).
    pub async fn list_deleted(&self) -> Result<Vec<BranchWorkspace>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM branch_workspaces WHERE deleted_at IS NOT NULL \
                 ORDER BY created_at, branch_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter().map(row_to_workspace).collect()
    }

    /// Stamp the branch as just entered. Returns whether a row was updated, so
    /// a caller can treat a missing row as "nothing to record" rather than an
    /// error: entering is best-effort activity reporting, never a gate.
    pub async fn touch_entered(&self, branch_id: &str) -> Result<bool> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            "UPDATE branch_workspaces SET last_entered_at = ? \
             WHERE branch_id = ? AND deleted_at IS NULL",
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(branch_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Tombstone the branch after its resources were confirmed reclaimed. The
    /// row is kept, not deleted, so a stale handle still gets "was deleted at
    /// <ts>"; the partial unique index stops counting the name from this point,
    /// which is what makes a `--name` reusable. Idempotent: a second call on an
    /// already-tombstoned branch reports `false` and changes nothing.
    pub async fn mark_deleted(&self, branch_id: &str) -> Result<bool> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            "UPDATE branch_workspaces SET deleted_at = ? \
             WHERE branch_id = ? AND deleted_at IS NULL",
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(branch_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;
    use crate::connection::Database;

    fn sample<'a>(branch_id: &'a str, name: Option<&'a str>) -> NewBranchWorkspace<'a> {
        NewBranchWorkspace {
            branch_id,
            name,
            exec_path: "/tmp/ah-zfs-clones/clone/repo",
            source_path: "/srv/repo",
            workspace_root: None,
            provider: "zfs",
            working_copy: "cow-overlay",
            cleanup_token: Some("zfs:ah_1_2"),
            task_branch: Some("task-42"),
            parent_branch_id: None,
            created_by_session: None,
            interpose: None,
        }
    }

    /// Every field a recorded branch carries survives a write/read round trip,
    /// which is the whole point of the relation: `ah branch exec` reconstructs
    /// the branch context from it in a later process.
    #[tokio::test]
    async fn branch_workspace_round_trips() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = BranchWorkspaceStore::new(db.pool());

        let recorded = store.record(&sample("branch-a", Some("feature"))).await.expect("record");
        let read = store.get("branch-a").await.expect("get").expect("row exists");
        assert_eq!(read, recorded);
        assert_eq!(read.exec_path, "/tmp/ah-zfs-clones/clone/repo");
        assert_eq!(read.source_path, "/srv/repo");
        assert_eq!(read.provider, "zfs");
        assert_eq!(read.working_copy, "cow-overlay");
        assert_eq!(read.cleanup_token.as_deref(), Some("zfs:ah_1_2"));
        assert_eq!(read.task_branch.as_deref(), Some("task-42"));
        assert!(read.is_live());
        assert_eq!(read.label(), "feature (branch-a)");

        // Resolution by name finds the same row.
        let by_name = store.find_live_by_name("feature").await.expect("find by name");
        assert_eq!(
            by_name.as_ref().map(|w| w.branch_id.as_str()),
            Some("branch-a")
        );

        // An unknown id and an unknown name are both "no row", not an error.
        assert!(store.get("branch-missing").await.expect("get missing").is_none());
        assert!(store.find_live_by_name("nope").await.expect("find missing").is_none());
    }

    /// A live `--name` is unique — the second create is refused naming the
    /// branch that holds it — and becomes available again once that branch is
    /// tombstoned, so a user can recreate `my-feature` after deleting it.
    #[tokio::test]
    async fn branch_workspace_live_name_is_unique_but_reusable_after_delete() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = BranchWorkspaceStore::new(db.pool());

        store.record(&sample("branch-a", Some("shared"))).await.expect("first record");
        let clash = store
            .record(&sample("branch-b", Some("shared")))
            .await
            .expect_err("a live name must not be reusable");
        let message = clash.to_string();
        assert!(
            message.contains("shared") && message.contains("branch-a"),
            "the clash must name the name and its holder, got: {message}"
        );

        // An unnamed branch is never a clash, however many there are.
        store.record(&sample("branch-c", None)).await.expect("first unnamed");
        store.record(&sample("branch-d", None)).await.expect("second unnamed");

        assert!(store.mark_deleted("branch-a").await.expect("tombstone"));
        store
            .record(&sample("branch-b", Some("shared")))
            .await
            .expect("the name is free once its branch is reclaimed");
        let live = store.find_live_by_name("shared").await.expect("find").expect("one live row");
        assert_eq!(live.branch_id, "branch-b");
    }

    /// `list_live` is the listing surface, so it must exclude tombstones; `get`
    /// keeps them, so a stale handle can be told it was deleted rather than
    /// never having existed.
    #[tokio::test]
    async fn branch_workspace_list_live_excludes_tombstones() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = BranchWorkspaceStore::new(db.pool());
        store.record(&sample("branch-live", Some("live"))).await.expect("record live");
        store.record(&sample("branch-gone", Some("gone"))).await.expect("record doomed");
        assert!(store.mark_deleted("branch-gone").await.expect("tombstone"));
        // A second tombstone is a no-op, not an error or a changed timestamp.
        assert!(!store.mark_deleted("branch-gone").await.expect("re-tombstone"));

        let ids: Vec<String> = store
            .list_live()
            .await
            .expect("list")
            .into_iter()
            .map(|w| w.branch_id)
            .collect();
        assert_eq!(ids, vec!["branch-live".to_string()]);

        let tombstone = store.get("branch-gone").await.expect("get").expect("row kept");
        assert!(tombstone.deleted_at.is_some());
        assert!(!tombstone.is_live());
        // `find_by_name` still sees it, which is how "was deleted" is reported.
        assert_eq!(store.find_by_name("gone").await.expect("find").len(), 1);
        assert!(store.find_live_by_name("gone").await.expect("find live").is_none());
    }

    /// `touch_entered` records activity for a live branch and reports "nothing
    /// recorded" for an unknown or tombstoned one, because entering is
    /// best-effort reporting and must never fail a launch.
    #[tokio::test]
    async fn branch_workspace_touch_entered_sets_last_entered_at() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = BranchWorkspaceStore::new(db.pool());
        store.record(&sample("branch-a", None)).await.expect("record");
        assert!(
            store
                .get("branch-a")
                .await
                .expect("get")
                .expect("row")
                .last_entered_at
                .is_none()
        );

        assert!(store.touch_entered("branch-a").await.expect("touch"));
        let touched = store.get("branch-a").await.expect("get").expect("row");
        let entered = touched.last_entered_at.expect("last_entered_at is set");
        assert!(
            chrono::DateTime::parse_from_rfc3339(&entered).is_ok(),
            "last_entered_at must be RFC-3339, got: {entered}"
        );

        assert!(!store.touch_entered("branch-missing").await.expect("touch missing"));
        assert!(store.mark_deleted("branch-a").await.expect("tombstone"));
        assert!(
            !store.touch_entered("branch-a").await.expect("touch tombstone"),
            "a reclaimed branch has no working copy to enter"
        );
    }
}
