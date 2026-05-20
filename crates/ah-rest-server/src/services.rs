// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Business logic services

use crate::models::SessionStore;
use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator, local_branches_enumerator::LocalBranchesEnumerator,
};
use ah_local_db::Database;
use ah_rest_api_contract::{
    AutocompleteFile, AutocompleteResponse, AutocompleteWorkflow, AutocompleteWorkspaceTerm,
    BranchInfo, CreateTaskRequest, CreateTaskResponse, FilterQuery, LogEntry, LogQuery, Session,
    SessionEvent, SessionListResponse, SessionLogsResponse, SessionStatus, TaskLinks,
};
use futures::StreamExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Session service for managing session lifecycle
pub struct SessionService {
    store: Arc<dyn SessionStore>,
}

impl SessionService {
    pub fn new(store: Arc<dyn SessionStore>) -> Self {
        Self { store }
    }

    /// Create a new session from task request
    pub async fn create_session(
        &self,
        request: &CreateTaskRequest,
    ) -> anyhow::Result<CreateTaskResponse> {
        let session_ids = self.store.create_session(request).await?;

        Ok(CreateTaskResponse {
            task_id: uuid::Uuid::new_v4().to_string(),
            session_ids: session_ids.clone(),
            status: SessionStatus::Queued,
            links: TaskLinks {
                self_link: format!("/api/v1/tasks/{}", session_ids.join(",")),
                events: format!("/api/v1/tasks/{}/events", session_ids.join(",")),
                logs: format!("/api/v1/tasks/{}/logs", session_ids.join(",")),
            },
            fleet: None, // Fleet assignment is handled in the task handler
            phase: None,
            executive_summary: None,
            elapsed_ms: None,
        })
    }

    /// Get session by ID
    pub async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<Session>> {
        if let Some(internal_session) = self.store.get_session(session_id).await? {
            Ok(Some(internal_session.session))
        } else {
            Ok(None)
        }
    }

    /// List sessions with filtering
    pub async fn list_sessions(
        &self,
        filters: &FilterQuery,
    ) -> anyhow::Result<SessionListResponse> {
        let sessions = self.store.list_sessions(filters).await?;
        let total = sessions.len() as u32;

        Ok(SessionListResponse {
            items: sessions,
            next_page: None, // TODO: Implement pagination
            total: Some(total),
        })
    }

    /// Update session status
    pub async fn update_session_status(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> anyhow::Result<()> {
        if let Some(mut internal_session) = self.store.get_session(session_id).await? {
            internal_session.session.status = status;
            self.store.update_session(session_id, &internal_session).await?;
        }
        Ok(())
    }

    /// Delete session
    pub async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.store.delete_session(session_id).await
    }

    /// Add event to session
    pub async fn add_session_event(
        &self,
        session_id: &str,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        self.store.add_session_event(session_id, event).await
    }

    /// Add log to session
    pub async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()> {
        self.store.add_session_log(session_id, log).await
    }

    /// Get session logs
    pub async fn get_session_logs(
        &self,
        session_id: &str,
        query: &LogQuery,
    ) -> anyhow::Result<SessionLogsResponse> {
        let logs = self.store.get_session_logs(session_id, query).await?;

        Ok(SessionLogsResponse {
            items: logs,
            next_page: None, // TODO: Implement pagination
        })
    }

    /// Get session events
    pub async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.store.get_session_events(session_id).await
    }
}

/// Task service for managing draft tasks
pub struct TaskService {
    // TODO: Implement draft task storage
}

impl TaskService {
    pub fn new() -> Self {
        Self {}
    }

    // TODO: Implement draft task methods
}

impl Default for TaskService {
    fn default() -> Self {
        Self::new()
    }
}

/// Repository service for repository-related operations
pub struct RepositoryService {
    database: Arc<Database>,
    /// Cache of workspace terms enumerators keyed by repository ID.
    /// This ensures the background indexing task runs once per repository
    /// and persists across autocomplete requests.
    workspace_terms_cache: Arc<RwLock<HashMap<String, Arc<dyn WorkspaceTermsEnumerator>>>>,
}

impl RepositoryService {
    pub fn new(database: Arc<Database>) -> Self {
        Self {
            database,
            workspace_terms_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Get branches for a repository
    pub async fn get_repository_branches(
        &self,
        repository_id: &str,
    ) -> anyhow::Result<Vec<BranchInfo>> {
        use ah_core::DatabaseManager;
        let db_manager = DatabaseManager::with_database((*self.database).clone());
        let branches_enumerator = LocalBranchesEnumerator::new(db_manager);
        let branches = branches_enumerator.list_branches(repository_id).await;
        Ok(branches
            .into_iter()
            .map(|branch| BranchInfo {
                name: branch.name,
                is_default: branch.is_default,
                last_commit: branch.last_commit,
            })
            .collect())
    }

    /// Get files for a repository
    pub async fn get_repository_files(
        &self,
        repository_id: &str,
    ) -> anyhow::Result<Vec<ah_core::workspace_files_enumerator::RepositoryFile>> {
        use ah_core::DatabaseManager;
        let db_manager = DatabaseManager::with_database((*self.database).clone());

        // Get repository info from database
        let repo_record = db_manager
            .get_repository_by_id(repository_id.parse::<i64>()?)
            .await
            .map_err(|e| anyhow::anyhow!("Database error: {}", e))?
            .ok_or_else(|| anyhow::anyhow!("Repository not found: {}", repository_id))?;

        let root_path = repo_record
            .root_path
            .ok_or_else(|| anyhow::anyhow!("Repository has no root path: {}", repository_id))?;

        // Use VcsRepo to get files
        let vcs_repo = ah_repo::VcsRepo::new(&root_path)
            .map_err(|e| anyhow::anyhow!("Failed to open repository at {}: {}", root_path, e))?;

        let mut stream = vcs_repo
            .stream_repository_files()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to stream repository files: {}", e))?;

        let mut files = Vec::new();
        while let Some(result) = stream.next().await {
            match result {
                Ok(file) => files.push(ah_core::workspace_files_enumerator::RepositoryFile {
                    path: file.path,
                    detail: file.detail,
                }),
                Err(e) => return Err(anyhow::anyhow!("Error reading file: {}", e)),
            }
        }

        Ok(files)
    }

    /// Unified autocomplete for files and workflows.
    ///
    /// Performs fuzzy matching on file paths and workflow names, returning results
    /// for the requested types in a single response.
    ///
    /// Unified autocomplete supporting all completion contexts.
    ///
    /// # Arguments
    ///
    /// * `repository_id` - Repository to search in
    /// * `query` - Optional search query for fuzzy matching
    /// * `include_files` - Whether to include file results
    /// * `include_workflows` - Whether to include workflow results
    /// * `include_workspace_terms` - Whether to include workspace term results
    /// * `include_paths` - Whether to include absolute path results
    /// * `include_commands` - Whether to include shell command results
    /// * `include_hidden` - Optional override for hidden-file inclusion
    /// * `current_path` - Current directory path for resolving absolute paths
    /// * `limit` - Maximum results per type (capped at 50)
    #[allow(clippy::too_many_arguments)]
    pub async fn autocomplete(
        &self,
        repository_id: &str,
        query: Option<&str>,
        include_files: bool,
        include_workflows: bool,
        include_workspace_terms: bool,
        include_paths: bool,
        include_commands: bool,
        include_hidden: Option<bool>,
        current_path: Option<&str>,
        limit: u32,
    ) -> anyhow::Result<AutocompleteResponse> {
        let query_str = query.unwrap_or("");
        let limit = limit.min(50) as usize;

        let files = if include_files {
            Some(self.search_files_internal(repository_id, query, limit).await?)
        } else {
            None
        };

        let workflows = if include_workflows {
            Some(self.search_workflows_internal(repository_id, query, limit).await?)
        } else {
            None
        };

        let workspace_terms = if include_workspace_terms {
            Some(self.search_workspace_terms_internal(repository_id, query, limit).await?)
        } else {
            None
        };

        let paths = if include_paths {
            let current_path = current_path.filter(|path| !path.trim().is_empty());
            let default_path = if current_path.is_none() {
                self.repository_root_path(repository_id).await.ok()
            } else {
                None
            };
            let current_path = current_path.map(PathBuf::from).or(default_path);
            Some(ah_core::autocomplete::complete_filesystem_paths(
                query_str,
                current_path.as_deref(),
                include_hidden.unwrap_or(false),
                limit,
            ))
        } else {
            None
        };

        let commands = if include_commands {
            let path_env = std::env::var("PATH").unwrap_or_default();
            Some(ah_core::autocomplete::complete_shell_commands(
                &path_env, query_str, limit,
            ))
        } else {
            None
        };

        Ok(AutocompleteResponse {
            repository_id: repository_id.to_string(),
            query: query_str.to_string(),
            files,
            workflows,
            workspace_terms,
            paths,
            commands,
        })
    }

    async fn repository_root_path(&self, repository_id: &str) -> anyhow::Result<PathBuf> {
        use ah_core::DatabaseManager;
        let db_manager = DatabaseManager::with_database((*self.database).clone());
        let repo_record = db_manager
            .get_repository_by_id(repository_id.parse::<i64>()?)
            .await
            .map_err(|e| anyhow::anyhow!("Database error: {}", e))?
            .ok_or_else(|| anyhow::anyhow!("Repository not found: {}", repository_id))?;
        let root_path = repo_record
            .root_path
            .ok_or_else(|| anyhow::anyhow!("Repository has no root path: {}", repository_id))?;
        Ok(PathBuf::from(root_path))
    }

    /// Internal file search implementation.
    async fn search_files_internal(
        &self,
        repository_id: &str,
        query: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<AutocompleteFile>> {
        let all_files = self.get_repository_files(repository_id).await?;
        let query_lower = query.map(|q| q.to_lowercase());

        let mut scored_files: Vec<(AutocompleteFile, f64)> = all_files
            .into_iter()
            .filter_map(|file| {
                let score = match &query_lower {
                    Some(q) if !q.is_empty() => Self::calculate_file_relevance(&file.path, q),
                    _ => 1.0,
                };

                if score > 0.0 {
                    let is_dir = file.path.ends_with('/');
                    // NOTE: Directory entries are represented with a trailing `/` (e.g. `src/`).
                    // `rsplit('/').next()` would yield `""` in that case, so trim first.
                    let path_for_basename = file.path.trim_end_matches('/');
                    let basename = path_for_basename
                        .rsplit('/')
                        .next()
                        .unwrap_or(path_for_basename)
                        .to_string();
                    Some((
                        AutocompleteFile {
                            path: file.path,
                            entry_type: Some(if is_dir { "directory" } else { "file" }.to_string()),
                            basename: Some(basename),
                            relevance_score: score,
                        },
                        score,
                    ))
                } else {
                    None
                }
            })
            .collect();

        scored_files.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        Ok(scored_files.into_iter().take(limit).map(|(f, _)| f).collect())
    }

    /// Internal workflow search implementation.
    async fn search_workflows_internal(
        &self,
        repository_id: &str,
        query: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<AutocompleteWorkflow>> {
        use ah_core::DatabaseManager;
        let db_manager = DatabaseManager::with_database((*self.database).clone());

        let repo_record = db_manager
            .get_repository_by_id(repository_id.parse::<i64>()?)
            .await
            .map_err(|e| anyhow::anyhow!("Database error: {}", e))?
            .ok_or_else(|| anyhow::anyhow!("Repository not found: {}", repository_id))?;

        let root_path = repo_record
            .root_path
            .ok_or_else(|| anyhow::anyhow!("Repository has no root path: {}", repository_id))?;

        let workflows_dir = std::path::Path::new(&root_path).join(".agents/workflows");
        let mut workflows = Vec::new();

        if workflows_dir.exists() && workflows_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&workflows_dir) {
                for entry in entries.filter_map(|e| e.ok()) {
                    let path = entry.path();
                    if path.is_file() {
                        if let Some(ext) = path.extension() {
                            if ext == "yaml" || ext == "yml" {
                                let name = path
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("unknown")
                                    .to_string();

                                let description = Self::extract_workflow_description(&path);
                                let rel_path = path
                                    .strip_prefix(&root_path)
                                    .map(|p| p.to_string_lossy().to_string())
                                    .unwrap_or_else(|_| path.to_string_lossy().to_string());

                                workflows.push(AutocompleteWorkflow {
                                    name,
                                    path: rel_path,
                                    description,
                                    relevance_score: 1.0,
                                });
                            }
                        }
                    }
                }
            }
        }

        let query_lower = query.map(|q| q.to_lowercase());
        if let Some(q) = &query_lower {
            if !q.is_empty() {
                for workflow in &mut workflows {
                    workflow.relevance_score = Self::calculate_workflow_relevance(workflow, q);
                }
                workflows.retain(|w| w.relevance_score > 0.0);
            }
        }

        workflows.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.name.cmp(&b.name))
        });

        workflows.truncate(limit);
        Ok(workflows)
    }

    /// Search workspace terms using the repository's indexed dictionary.
    ///
    /// Uses prefix-based, case-insensitive matching against the workspace term
    /// index. When no index is available (e.g. the repository has not been
    /// scanned yet), returns an empty list.
    async fn search_workspace_terms_internal(
        &self,
        repository_id: &str,
        query: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<AutocompleteWorkspaceTerm>> {
        let query_str = query.unwrap_or("");
        if query_str.is_empty() {
            return Ok(Vec::new());
        }

        // Get or create a cached workspace terms enumerator for this repository
        let terms_enum = self.get_or_create_workspace_terms_enumerator(repository_id).await?;

        let outcome = terms_enum.lookup(query_str, limit);

        let results: Vec<AutocompleteWorkspaceTerm> = outcome
            .entries
            .into_iter()
            .map(|entry| AutocompleteWorkspaceTerm {
                term: entry.term.clone(),
                context: None,
                relevance_score: (entry.weight as f64 / 100.0).min(1.0),
            })
            .collect();

        Ok(results)
    }

    /// Get or create a cached workspace terms enumerator for the given repository.
    ///
    /// This ensures that the background indexing task is started once per repository
    /// and the enumerator persists across multiple autocomplete requests.
    async fn get_or_create_workspace_terms_enumerator(
        &self,
        repository_id: &str,
    ) -> anyhow::Result<Arc<dyn WorkspaceTermsEnumerator>> {
        // First check if we already have a cached enumerator
        {
            let cache = self.workspace_terms_cache.read().unwrap();
            if let Some(enumerator) = cache.get(repository_id) {
                return Ok(Arc::clone(enumerator));
            }
        }

        // Build a workspace-terms enumerator for this repository. The local
        // backend keeps the term dictionary in-memory; the server mirrors this
        // by constructing one on-the-fly from the repository's file index.
        use ah_core::DatabaseManager;
        let db_manager = DatabaseManager::with_database((*self.database).clone());

        let repo_record = db_manager
            .get_repository_by_id(repository_id.parse::<i64>()?)
            .await
            .map_err(|e| anyhow::anyhow!("Database error: {}", e))?
            .ok_or_else(|| anyhow::anyhow!("Repository not found: {}", repository_id))?;

        let root_path = repo_record
            .root_path
            .ok_or_else(|| anyhow::anyhow!("Repository has no root path: {}", repository_id))?;

        // Build a workspace-terms enumerator from the repository's file list.
        let root = std::path::PathBuf::from(&root_path);
        let vcs_repo = ah_repo::VcsRepo::new(&root)
            .map_err(|e| anyhow::anyhow!("Failed to open repo: {e}"))?;
        let files_enum: Arc<dyn WorkspaceFilesEnumerator> = Arc::new(vcs_repo);
        let terms_enum: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
            DefaultWorkspaceTermsEnumerator::new(Arc::clone(&files_enum)),
        );

        // Cache the enumerator for future use
        {
            let mut cache = self.workspace_terms_cache.write().unwrap();
            cache.insert(repository_id.to_string(), Arc::clone(&terms_enum));
        }

        Ok(terms_enum)
    }

    /// Calculate relevance score for a file path against a query.
    fn calculate_file_relevance(path: &str, query: &str) -> f64 {
        let path_lower = path.to_lowercase();
        // Directory entries end with `/` which would produce an empty "filename".
        let filename = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_lowercase();

        if path_lower == query {
            return 1.0;
        }
        if path_lower.starts_with(query) {
            return 0.95;
        }
        if filename.starts_with(query) {
            return 0.90;
        }
        if filename.contains(query) {
            return 0.80;
        }
        if path_lower.contains(query) {
            return 0.70;
        }
        if Self::fuzzy_match(&path_lower, query) {
            let compactness = query.len() as f64 / path_lower.len() as f64;
            return 0.30 + (compactness * 0.30).min(0.30);
        }
        0.0
    }

    /// Check if all characters in the query appear in order in the target.
    fn fuzzy_match(target: &str, query: &str) -> bool {
        let mut target_chars = target.chars().peekable();
        for query_char in query.chars() {
            loop {
                match target_chars.next() {
                    Some(t) if t == query_char => break,
                    Some(_) => continue,
                    None => return false,
                }
            }
        }
        true
    }

    /// Calculate relevance score for a workflow against a query.
    fn calculate_workflow_relevance(workflow: &AutocompleteWorkflow, query: &str) -> f64 {
        let name_lower = workflow.name.to_lowercase();

        if name_lower == query {
            return 1.0;
        }
        if name_lower.starts_with(query) {
            return 0.95;
        }
        if name_lower.contains(query) {
            return 0.85;
        }
        if let Some(desc) = &workflow.description {
            if desc.to_lowercase().contains(query) {
                return 0.70;
            }
        }
        if Self::fuzzy_match(&name_lower, query) {
            return 0.50;
        }
        0.0
    }

    /// Extract description from a workflow YAML file.
    fn extract_workflow_description(path: &std::path::Path) -> Option<String> {
        let content = std::fs::read_to_string(path).ok()?;
        let content = if content.len() > 4096 {
            &content[..4096]
        } else {
            &content
        };

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("description:") {
                let value = trimmed.strip_prefix("description:").unwrap().trim();
                if !value.is_empty() && value != "|" && value != ">" {
                    let value = value.trim_matches('"').trim_matches('\'');
                    return Some(value.to_string());
                }
            }
        }
        None
    }
}
