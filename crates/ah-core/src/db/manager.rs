// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database integration for task and session persistence.

use ah_local_db::models::{DraftRecord, DraftStore};
use ah_local_db::{
    AgentRecord, AgentStore, Database, FsSnapshotRecord, FsSnapshotStore, RepoRecord, RepoStore,
    RuntimeStore, SessionRecord, SessionStore, TaskLaunchParamsRecord, TaskLaunchParamsStore,
    TenantContext,
};
use ah_repo::VcsRepo;

use crate::repository::{RepositoryInfo, RepositoryRegistry, RepositoryState};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Database manager for AH core operations.
#[derive(Clone)]
pub struct DatabaseManager {
    db: Database,
}

impl DatabaseManager {
    /// Create a new database manager with default database path.
    pub async fn new() -> crate::Result<Self> {
        let db = Database::open_default().await?;
        Ok(Self { db })
    }

    /// Create a new database manager with custom database path.
    pub async fn with_path(url: &str) -> crate::Result<Self> {
        let db = Database::open(url, &ah_local_db::PoolConfig::default()).await?;
        Ok(Self { db })
    }

    /// Create a database manager with an existing database instance.
    pub fn with_database(db: Database) -> Self {
        Self { db }
    }

    /// Get or create repository record.
    pub async fn get_or_create_repo(&self, repo: &VcsRepo) -> crate::Result<i64> {
        let root_path = repo.root().to_string_lossy().to_string();
        let default_branch = repo.default_branch();
        let remote_url = repo.default_remote_http_url().ok().flatten();

        let tenant = TenantContext::default();
        let repo_store = RepoStore::new(self.db.pool(), &tenant);

        // Try to find existing repo
        if let Some(existing) = repo_store.get_by_root_path(&root_path).await? {
            return Ok(existing.id);
        }
        if let Some(remote_url) = remote_url.as_deref() {
            if let Some(existing) = repo_store.get_by_remote_url(remote_url).await? {
                return Ok(existing.id);
            }
        }

        // The legacy `repos` table treats `remote_url` as tenant-unique, so a
        // second clone of the same upstream repo should reuse the existing row
        // instead of raising a uniqueness error during task/session creation.
        let record = RepoRecord {
            id: 0, // Will be set by autoincrement
            vcs: repo.vcs_type().to_string(),
            root_path: Some(root_path.clone()),
            remote_url: remote_url.clone(),
            default_branch: Some(default_branch.to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        match repo_store.insert(&record).await {
            Ok(id) => Ok(id),
            Err(insert_error) => {
                if let Some(existing) = repo_store.get_by_root_path(&root_path).await? {
                    return Ok(existing.id);
                }
                if let Some(remote_url) = remote_url.as_deref() {
                    if let Some(existing) = repo_store.get_by_remote_url(remote_url).await? {
                        return Ok(existing.id);
                    }
                }
                Err(insert_error.into())
            }
        }
    }

    /// List all repositories.
    pub async fn list_repositories(&self) -> crate::Result<Vec<RepoRecord>> {
        let tenant = TenantContext::default();
        let repo_store = RepoStore::new(self.db.pool(), &tenant);
        repo_store
            .list()
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to list repositories: {}", e)))
    }

    /// Get repository by ID.
    pub async fn get_repository_by_id(&self, id: i64) -> crate::Result<Option<RepoRecord>> {
        let tenant = TenantContext::default();
        let repo_store = RepoStore::new(self.db.pool(), &tenant);
        repo_store
            .get_by_id(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get repository by ID: {}", e)))
    }

    /// List all draft tasks.
    pub async fn list_drafts(&self) -> crate::Result<Vec<DraftRecord>> {
        let tenant = TenantContext::default();
        let draft_store = DraftStore::new(self.db.pool(), &tenant);
        draft_store
            .list()
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to list drafts: {}", e)))
    }

    /// Get draft by ID.
    pub async fn get_draft_by_id(&self, id: &str) -> crate::Result<Option<DraftRecord>> {
        let tenant = TenantContext::default();
        let draft_store = DraftStore::new(self.db.pool(), &tenant);
        draft_store
            .get_by_id(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get draft by ID: {}", e)))
    }

    /// Save a draft task (insert or update).
    pub async fn save_draft(&self, record: &DraftRecord) -> crate::Result<()> {
        let tenant = TenantContext::default();
        let draft_store = DraftStore::new(self.db.pool(), &tenant);

        // Check if draft already exists
        if draft_store.get_by_id(&record.id).await?.is_some() {
            // Update existing draft
            draft_store
                .update(record)
                .await
                .map_err(|e| crate::Error::generic(format!("Failed to update draft: {}", e)))
        } else {
            // Insert new draft
            draft_store
                .insert(record)
                .await
                .map_err(|e| crate::Error::generic(format!("Failed to insert draft: {}", e)))
        }
    }

    /// Delete a draft task.
    pub async fn delete_draft(&self, id: &str) -> crate::Result<()> {
        let tenant = TenantContext::default();
        let draft_store = DraftStore::new(self.db.pool(), &tenant);
        draft_store
            .delete(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to delete draft: {}", e)))
    }

    /// Get or create agent record.
    pub async fn get_or_create_agent(&self, name: &str, version: &str) -> crate::Result<i64> {
        let tenant = TenantContext::default();
        let agent_store = AgentStore::new(self.db.pool(), &tenant);

        // Try to find existing agent
        if let Some(existing) = agent_store.get_by_name_version(name, version).await? {
            return Ok(existing.id);
        }

        // Create new agent record
        let record = AgentRecord {
            id: 0, // Will be set by autoincrement
            name: name.to_string(),
            version: version.to_string(),
            metadata: None,
        };

        Ok(agent_store.insert(&record).await?)
    }

    /// Get or create runtime record (defaults to local).
    pub async fn get_or_create_local_runtime(&self) -> crate::Result<i64> {
        let tenant = TenantContext::default();
        let runtime_store = RuntimeStore::new(self.db.pool(), &tenant);
        Ok(runtime_store.get_or_insert_local().await?)
    }

    /// Create a new session record.
    pub async fn create_session(&self, session_record: &SessionRecord) -> crate::Result<()> {
        let tenant = TenantContext::default();
        let session_store = SessionStore::new(self.db.pool(), &tenant);
        Ok(session_store.insert(session_record).await?)
    }

    /// Create a new task launch params record (legacy).
    pub async fn create_task_record(
        &self,
        task_record: &TaskLaunchParamsRecord,
    ) -> crate::Result<i64> {
        let tenant = TenantContext::default();
        let task_store = TaskLaunchParamsStore::new(self.db.pool(), &tenant);
        Ok(task_store.insert(task_record).await?)
    }

    /// Create a filesystem snapshot record.
    pub async fn create_fs_snapshot(
        &self,
        snapshot_record: &FsSnapshotRecord,
    ) -> crate::Result<i64> {
        let tenant = TenantContext::default();
        let snapshot_store = FsSnapshotStore::new(self.db.pool(), &tenant);
        Ok(snapshot_store.insert(snapshot_record).await?)
    }

    /// Update session status.
    pub async fn update_session_status(
        &self,
        session_id: &str,
        status: &str,
        ended_at: Option<&str>,
    ) -> crate::Result<()> {
        let tenant = TenantContext::default();
        let session_store = SessionStore::new(self.db.pool(), &tenant);
        Ok(session_store.update_status(session_id, status, ended_at).await?)
    }

    /// Generate a new ULID-style session ID.
    pub fn generate_session_id() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    /// Ensure the given repository is present in the `repository_catalog` table.
    ///
    /// The repository modal and `LocalRepositoriesEnumerator` read from
    /// `repository_catalog` (via `RepositoryRegistry`), while the legacy
    /// `get_or_create_repo()` only populates the older `repos` table.
    /// This method bridges the gap by upserting into `repository_catalog`
    /// at TUI startup so that repositories are visible in the selector.
    pub async fn ensure_in_repository_catalog(&self, repo: &VcsRepo) -> crate::Result<()> {
        let registry = RepositoryRegistry::with_default_config(self.db.clone())
            .map_err(|e| crate::Error::generic(format!("Failed to create registry: {e}")))?;

        let root = repo.root();
        let canonical_path = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());

        // If the repo is already in the catalog, just touch its last_accessed timestamp.
        if let Ok(Some(existing)) = registry.get_by_path(&canonical_path).await {
            let _ = registry.touch(&existing.id).await;
            return Ok(());
        }

        // Build a RepositoryInfo following the same pattern as `ah repo add`.
        let name = canonical_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let mut hasher = DefaultHasher::new();
        canonical_path.hash(&mut hasher);
        let id = format!("{:x}", hasher.finish());

        let remote_url = repo.default_remote_http_url().ok().flatten();
        let current_branch = repo.current_branch().ok();

        let mut info = RepositoryInfo::new(id, name, canonical_path, repo.vcs_type());
        info.remote_url = remote_url;
        info.current_branch = current_branch;
        info.default_branch = Some(repo.default_branch().to_string());
        info.state = RepositoryState::Healthy;

        registry
            .add(info)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to add repo to catalog: {e}")))?;

        Ok(())
    }

    /// Get access to the underlying database for advanced operations.
    pub fn database(&self) -> &Database {
        &self.db
    }
}
