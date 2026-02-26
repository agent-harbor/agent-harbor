// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database integration for task and session persistence.

use ah_local_db::models::{
    DraftRecord, DraftStore, RepositoryCatalogRecord, RepositoryCatalogStore,
};
use ah_local_db::{
    AgentRecord, AgentStore, CreateTaskParams, Database, FsSnapshotRecord, FsSnapshotStore,
    RepoRecord, RepoStore, RuntimeStore, SessionRecord, SessionStore, TaskFilter, TaskId,
    TaskLaunchParamsRecord, TaskLaunchParamsStore, TaskRecord, TaskStore, TenantContext,
    UpdateTaskParams,
};
use ah_repo::VcsRepo;

/// Database manager for AH core operations.
///
/// The manager holds a tenant context that scopes all database operations.
/// For single-user mode, the default tenant is used. For multi-tenant mode,
/// create a manager with a specific tenant context using `with_tenant()`.
#[derive(Clone)]
pub struct DatabaseManager {
    db: Database,
    tenant: TenantContext,
}

impl DatabaseManager {
    /// Create a new database manager with default database path and default tenant.
    pub async fn new() -> crate::Result<Self> {
        let db = Database::open_default().await?;
        Ok(Self {
            db,
            tenant: TenantContext::default(),
        })
    }

    /// Create a new database manager with custom database path and default tenant.
    pub async fn with_path(url: &str) -> crate::Result<Self> {
        let db = Database::open(url, &ah_local_db::PoolConfig::default()).await?;
        Ok(Self {
            db,
            tenant: TenantContext::default(),
        })
    }

    /// Create a database manager with an existing database instance and default tenant.
    pub fn with_database(db: Database) -> Self {
        Self {
            db,
            tenant: TenantContext::default(),
        }
    }

    /// Create a new database manager with a specific tenant context.
    ///
    /// Use this for multi-tenant scenarios where operations should be scoped
    /// to a specific tenant rather than the default tenant.
    pub fn with_tenant(self, tenant: TenantContext) -> Self {
        Self {
            db: self.db,
            tenant,
        }
    }

    /// Get the current tenant context.
    pub fn tenant(&self) -> &TenantContext {
        &self.tenant
    }

    /// Get or create repository record.
    pub async fn get_or_create_repo(&self, repo: &VcsRepo) -> crate::Result<i64> {
        let root_path = repo.root().to_string_lossy().to_string();
        let default_branch = repo.default_branch();

        let repo_store = RepoStore::new(self.db.pool(), &self.tenant);

        // Try to find existing repo
        if let Some(existing) = repo_store.get_by_root_path(&root_path).await? {
            return Ok(existing.id);
        }

        // Create new repo record
        let record = RepoRecord {
            id: 0, // Will be set by autoincrement
            vcs: repo.vcs_type().to_string(),
            root_path: Some(root_path),
            remote_url: repo.default_remote_http_url().ok().flatten(),
            default_branch: Some(default_branch.to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        Ok(repo_store.insert(&record).await?)
    }

    /// List all repositories.
    pub async fn list_repositories(&self) -> crate::Result<Vec<RepoRecord>> {
        let repo_store = RepoStore::new(self.db.pool(), &self.tenant);
        repo_store
            .list()
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to list repositories: {}", e)))
    }

    /// Get repository by ID.
    pub async fn get_repository_by_id(&self, id: i64) -> crate::Result<Option<RepoRecord>> {
        let repo_store = RepoStore::new(self.db.pool(), &self.tenant);
        repo_store
            .get_by_id(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get repository by ID: {}", e)))
    }

    /// List all draft tasks.
    pub async fn list_drafts(&self) -> crate::Result<Vec<DraftRecord>> {
        let draft_store = DraftStore::new(self.db.pool(), &self.tenant);
        draft_store
            .list()
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to list drafts: {}", e)))
    }

    /// Get draft by ID.
    pub async fn get_draft_by_id(&self, id: &str) -> crate::Result<Option<DraftRecord>> {
        let draft_store = DraftStore::new(self.db.pool(), &self.tenant);
        draft_store
            .get_by_id(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get draft by ID: {}", e)))
    }

    /// Save a draft task (insert or update).
    pub async fn save_draft(&self, record: &DraftRecord) -> crate::Result<()> {
        let draft_store = DraftStore::new(self.db.pool(), &self.tenant);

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
        let draft_store = DraftStore::new(self.db.pool(), &self.tenant);
        draft_store
            .delete(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to delete draft: {}", e)))
    }

    /// Get or create agent record.
    pub async fn get_or_create_agent(&self, name: &str, version: &str) -> crate::Result<i64> {
        let agent_store = AgentStore::new(self.db.pool(), &self.tenant);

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
        let runtime_store = RuntimeStore::new(self.db.pool(), &self.tenant);
        Ok(runtime_store.get_or_insert_local().await?)
    }

    /// Create a new session record.
    pub async fn create_session(&self, session_record: &SessionRecord) -> crate::Result<()> {
        let session_store = SessionStore::new(self.db.pool(), &self.tenant);
        Ok(session_store.insert(session_record).await?)
    }

    /// Create a new task launch params record (legacy).
    pub async fn create_task_record(
        &self,
        task_record: &TaskLaunchParamsRecord,
    ) -> crate::Result<i64> {
        let task_store = TaskLaunchParamsStore::new(self.db.pool(), &self.tenant);
        Ok(task_store.insert(task_record).await?)
    }

    /// Create a filesystem snapshot record.
    pub async fn create_fs_snapshot(
        &self,
        snapshot_record: &FsSnapshotRecord,
    ) -> crate::Result<i64> {
        let snapshot_store = FsSnapshotStore::new(self.db.pool(), &self.tenant);
        Ok(snapshot_store.insert(snapshot_record).await?)
    }

    /// Update session status.
    pub async fn update_session_status(
        &self,
        session_id: &str,
        status: &str,
        ended_at: Option<&str>,
    ) -> crate::Result<()> {
        let session_store = SessionStore::new(self.db.pool(), &self.tenant);
        Ok(session_store.update_status(session_id, status, ended_at).await?)
    }

    /// Generate a new UUID v4 session ID.
    pub fn generate_session_id() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    /// Get access to the underlying database for advanced operations.
    pub fn database(&self) -> &Database {
        &self.db
    }

    // =========================================================================
    // First-class Task operations (TaskStore)
    // =========================================================================

    /// Create a new task and return the created record.
    ///
    /// This uses the first-class TaskStore (not the legacy TaskLaunchParamsStore).
    /// Tasks are the primary user-facing entity representing the user's unit of work.
    pub async fn create_task(&self, params: &CreateTaskParams) -> crate::Result<TaskRecord> {
        let task_store = TaskStore::new(self.db.pool(), &self.tenant);
        task_store
            .create(params)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to create task: {}", e)))
    }

    /// Get a task by its ID.
    ///
    /// Returns None if the task doesn't exist.
    pub async fn get_task(&self, id: &TaskId) -> crate::Result<Option<TaskRecord>> {
        let task_store = TaskStore::new(self.db.pool(), &self.tenant);
        task_store
            .get(id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get task: {}", e)))
    }

    /// List tasks with optional filtering.
    pub async fn list_tasks(&self, filter: &TaskFilter) -> crate::Result<Vec<TaskRecord>> {
        let task_store = TaskStore::new(self.db.pool(), &self.tenant);
        task_store
            .list(filter)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to list tasks: {}", e)))
    }

    /// Update a task with the given parameters.
    ///
    /// Returns an error if the task doesn't exist.
    pub async fn update_task(
        &self,
        id: &TaskId,
        params: &UpdateTaskParams,
    ) -> crate::Result<TaskRecord> {
        let task_store = TaskStore::new(self.db.pool(), &self.tenant);
        task_store
            .update(id, params)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to update task: {}", e)))
    }

    /// Get all sessions belonging to a task.
    pub async fn get_task_sessions(&self, task_id: &TaskId) -> crate::Result<Vec<SessionRecord>> {
        let task_store = TaskStore::new(self.db.pool(), &self.tenant);
        task_store
            .get_sessions(task_id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get task sessions: {}", e)))
    }

    // =========================================================================
    // Repository Catalog operations
    // =========================================================================

    /// Look up a repository in the catalog by its path.
    ///
    /// Returns the repository record if found, or None if the repository
    /// is not registered in the catalog.
    pub async fn get_repository_catalog_by_path(
        &self,
        path: &str,
    ) -> crate::Result<Option<RepositoryCatalogRecord>> {
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        store.get_by_path(path).await.map_err(|e| {
            crate::Error::generic(format!("Failed to lookup repository by path: {}", e))
        })
    }
}
