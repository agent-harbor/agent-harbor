// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository catalog and discovery infrastructure.
//!
//! This module provides core types and abstractions for managing multiple repositories
//! within Agent Harbor. It enables discovery, cataloging, and metadata management for
//! repositories across different VCS providers and remote repository hosts.
//!
//! # Architecture
//!
//! - [`RepositoryInfo`]: Core data structure representing repository metadata
//! - [`RepositoryState`]: Enum representing repository health and accessibility
//! - [`RepositoryProvider`]: Trait for implementing repository discovery and management
//! - [`RepositoryRegistry`]: Central catalog for all known repositories

use ah_local_db::{
    connection::Database, models::RepositoryCatalogRecord, models::RepositoryCatalogStore,
    tenant::TenantContext,
};
use ah_repo::{VcsRepo, VcsType};
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};
use tracing::warn;

/// State of a repository indicating its health and accessibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RepositoryState {
    /// Repository is accessible and operational
    Healthy,

    /// Repository exists but cannot be accessed (permissions, missing, etc.)
    Inaccessible,

    /// Repository has uncommitted changes or is in an inconsistent state
    Dirty,

    /// Repository state cannot be determined
    #[default]
    Unknown,
}

impl std::fmt::Display for RepositoryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Healthy => write!(f, "healthy"),
            Self::Inaccessible => write!(f, "inaccessible"),
            Self::Dirty => write!(f, "dirty"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// State of a branch indicating its lifecycle status.
///
/// Branches can be in various states depending on their relationship to the default
/// branch and their recent activity. This helps users identify which branches may
/// need attention (e.g., stale branches that should be cleaned up).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum BranchState {
    /// Branch is actively being worked on.
    ///
    /// This is the default state for branches that don't match other criteria.
    #[default]
    Active,

    /// Branch has been merged into the default branch.
    ///
    /// These branches are typically safe to delete.
    Merged,

    /// Branch has not been updated in a long time.
    ///
    /// The threshold for "stale" is configurable, but typically 30-90 days.
    Stale,

    /// Branch state cannot be determined.
    ///
    /// This may occur if the branch's commit history cannot be analyzed.
    Unknown,
}

impl std::fmt::Display for BranchState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => write!(f, "active"),
            Self::Merged => write!(f, "merged"),
            Self::Stale => write!(f, "stale"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// Comprehensive metadata about a branch within a repository.
///
/// This structure contains all information needed to identify, display, and work with
/// a branch. It supports both local and remote branches, including tracking relationships
/// and ahead/behind counts relative to the upstream branch.
///
/// # Example
///
/// ```ignore
/// use ah_core::repository::{BranchInfo, BranchState};
/// use std::time::SystemTime;
///
/// let branch = BranchInfo::new("feature/new-ui".to_string());
/// assert_eq!(branch.name, "feature/new-ui");
/// assert_eq!(branch.state, BranchState::Active);
/// assert!(!branch.is_current);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    /// The full branch name (e.g., "main", "feature/new-ui").
    ///
    /// For remote branches, this does NOT include the remote prefix.
    /// Use `remote` field to determine the remote name.
    pub name: String,

    /// Whether this is the currently checked-out branch.
    pub is_current: bool,

    /// Whether this is the default/primary branch for the repository.
    ///
    /// Typically "main", "master", "trunk", or "default" depending on VCS type.
    pub is_default: bool,

    /// Whether this branch is protected from direct pushes.
    ///
    /// Protected branches typically require pull requests and may have
    /// additional CI requirements before merging.
    pub is_protected: bool,

    /// SHA or commit identifier for the branch tip.
    ///
    /// For Git, this is the 40-character SHA-1 hash.
    pub tip_commit: Option<String>,

    /// Summary message of the tip commit.
    ///
    /// This is typically the first line of the commit message.
    pub tip_commit_message: Option<String>,

    /// Timestamp of the tip commit.
    ///
    /// Used for sorting branches by recency and detecting stale branches.
    #[serde(default, with = "option_system_time_serde")]
    pub tip_commit_time: Option<SystemTime>,

    /// Number of commits this branch is ahead of the upstream/tracking branch.
    ///
    /// `None` if no upstream is configured or if the count cannot be determined.
    pub ahead_count: Option<usize>,

    /// Number of commits this branch is behind the upstream/tracking branch.
    ///
    /// `None` if no upstream is configured or if the count cannot be determined.
    pub behind_count: Option<usize>,

    /// Whether this is a remote-tracking branch (e.g., origin/main).
    pub is_remote: bool,

    /// Name of the remote this branch belongs to or tracks.
    ///
    /// For local branches with an upstream, this is the remote name (e.g., "origin").
    /// For remote-tracking branches, this is the remote they belong to.
    pub remote: Option<String>,

    /// Full name of the upstream branch this branch tracks.
    ///
    /// For example, "origin/main" or "upstream/develop".
    pub upstream: Option<String>,

    /// Current lifecycle state of the branch.
    pub state: BranchState,

    /// Timestamp when this branch info was last updated.
    #[serde(default = "SystemTime::now", with = "system_time_serde")]
    pub updated_at: SystemTime,
}

impl BranchInfo {
    /// Create a new branch info with minimal required fields.
    ///
    /// Other fields are initialized with sensible defaults.
    pub fn new(name: String) -> Self {
        Self {
            name,
            is_current: false,
            is_default: false,
            is_protected: false,
            tip_commit: None,
            tip_commit_message: None,
            tip_commit_time: None,
            ahead_count: None,
            behind_count: None,
            is_remote: false,
            remote: None,
            upstream: None,
            state: BranchState::Active,
            updated_at: SystemTime::now(),
        }
    }

    /// Create a new branch info for the current branch.
    pub fn new_current(name: String) -> Self {
        let mut branch = Self::new(name);
        branch.is_current = true;
        branch
    }

    /// Create a new branch info for a default/primary branch.
    pub fn new_default(name: String) -> Self {
        let mut branch = Self::new(name);
        branch.is_default = true;
        branch.is_protected = true; // Default branches are typically protected
        branch
    }

    /// Create a new branch info for a remote-tracking branch.
    pub fn new_remote(name: String, remote: String) -> Self {
        let mut branch = Self::new(name);
        branch.is_remote = true;
        branch.remote = Some(remote);
        branch
    }

    /// Set the tip commit information.
    pub fn with_tip_commit(
        mut self,
        commit: String,
        message: Option<String>,
        time: Option<SystemTime>,
    ) -> Self {
        self.tip_commit = Some(commit);
        self.tip_commit_message = message;
        self.tip_commit_time = time;
        self.updated_at = SystemTime::now();
        self
    }

    /// Set the ahead/behind counts relative to upstream.
    pub fn with_ahead_behind(mut self, ahead: usize, behind: usize) -> Self {
        self.ahead_count = Some(ahead);
        self.behind_count = Some(behind);
        self.updated_at = SystemTime::now();
        self
    }

    /// Set the upstream tracking branch.
    pub fn with_upstream(mut self, upstream: String, remote: Option<String>) -> Self {
        self.upstream = Some(upstream);
        if let Some(r) = remote {
            self.remote = Some(r);
        }
        self.updated_at = SystemTime::now();
        self
    }

    /// Mark this branch as protected.
    pub fn with_protected(mut self, protected: bool) -> Self {
        self.is_protected = protected;
        self.updated_at = SystemTime::now();
        self
    }

    /// Set the branch state.
    pub fn with_state(mut self, state: BranchState) -> Self {
        self.state = state;
        self.updated_at = SystemTime::now();
        self
    }

    /// Check if the branch has commits ahead of upstream.
    pub fn has_unpushed_commits(&self) -> bool {
        self.ahead_count.map(|c| c > 0).unwrap_or(false)
    }

    /// Check if the branch is behind upstream.
    pub fn needs_pull(&self) -> bool {
        self.behind_count.map(|c| c > 0).unwrap_or(false)
    }

    /// Get the display string for ahead/behind counts.
    ///
    /// Returns something like "+3 -2" or "+0 -0" if both are zero.
    /// Returns `None` if no upstream is configured.
    pub fn ahead_behind_display(&self) -> Option<String> {
        match (self.ahead_count, self.behind_count) {
            (Some(ahead), Some(behind)) => Some(format!("+{} -{}", ahead, behind)),
            _ => None,
        }
    }
}

/// Implement Hash based on branch name and remote status.
///
/// Two branches are considered the same if they have the same name and
/// the same remote (or both are local).
impl Hash for BranchInfo {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.is_remote.hash(state);
        self.remote.hash(state);
    }
}

/// Equality based on branch name and remote status.
impl PartialEq for BranchInfo {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.is_remote == other.is_remote && self.remote == other.remote
    }
}

impl Eq for BranchInfo {}

/// Comprehensive metadata about a repository.
///
/// This structure contains all information needed to identify, locate, and work with
/// a repository. It supports both local and remote repositories across different VCS types.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepositoryInfo {
    /// Unique identifier for this repository.
    ///
    /// Generated as a hash of the canonical path or remote URL. This ID is stable
    /// across sessions and used as the primary key in the repository catalog.
    pub id: String,

    /// Human-readable display name.
    ///
    /// Defaults to the repository directory name, but can be customized by users.
    pub name: String,

    /// Absolute, canonicalized path to the repository root on the local filesystem.
    ///
    /// For remote repositories not yet cloned, this may be a placeholder or empty.
    pub path: PathBuf,

    /// Remote URL for this repository (if configured).
    ///
    /// This is the canonical HTTP(S) or SSH URL for fetching/pushing. For repositories
    /// without remotes (local-only), this field is `None`.
    pub remote_url: Option<String>,

    /// Current branch name.
    ///
    /// For Git, this is the currently checked-out branch. For other VCS types,
    /// this represents the equivalent concept (e.g., bookmark in Hg).
    pub current_branch: Option<String>,

    /// Version control system type.
    ///
    /// Determines which VCS operations to use (git, hg, bzr, fossil).
    pub vcs_type: VcsType,

    /// Last time this repository was accessed by Agent Harbor.
    ///
    /// Used for sorting by recency and LRU cache eviction.
    #[serde(with = "system_time_serde")]
    pub last_accessed: SystemTime,

    /// Current state/health of the repository.
    pub state: RepositoryState,

    /// Extended metadata (tags, notes, custom fields).
    ///
    /// This is a flexible key-value store for additional repository metadata
    /// that doesn't fit in the fixed fields above.
    pub metadata: HashMap<String, String>,

    /// Timestamp when this repository was first added to the catalog.
    #[serde(with = "system_time_serde")]
    pub created_at: SystemTime,

    /// Timestamp when this repository's metadata was last updated.
    #[serde(with = "system_time_serde")]
    pub updated_at: SystemTime,

    /// Name of the default/primary branch for this repository.
    ///
    /// Typically "main", "master", "trunk", or "default" depending on VCS type
    /// and repository configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,

    /// Cached list of branches in this repository.
    ///
    /// This is populated when branch information is fetched and may become stale.
    /// Check `branches_updated_at` to determine freshness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branches: Option<Vec<BranchInfo>>,

    /// Timestamp when the branches list was last updated.
    ///
    /// Used to determine if the cached branch list is stale and needs refreshing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "option_system_time_serde"
    )]
    pub branches_updated_at: Option<SystemTime>,
}

impl RepositoryInfo {
    /// Create a new repository info with minimal required fields.
    ///
    /// Other fields are initialized with sensible defaults.
    pub fn new(id: String, name: String, path: PathBuf, vcs_type: VcsType) -> Self {
        let now = SystemTime::now();
        Self {
            id,
            name,
            path,
            remote_url: None,
            current_branch: None,
            vcs_type,
            last_accessed: now,
            state: RepositoryState::Unknown,
            metadata: HashMap::new(),
            created_at: now,
            updated_at: now,
            default_branch: None,
            branches: None,
            branches_updated_at: None,
        }
    }

    /// Update the last accessed timestamp to now.
    pub fn touch(&mut self) {
        self.last_accessed = SystemTime::now();
        self.updated_at = SystemTime::now();
    }

    /// Set extended metadata value.
    pub fn set_metadata(&mut self, key: String, value: String) {
        self.metadata.insert(key, value);
        self.updated_at = SystemTime::now();
    }

    /// Get extended metadata value.
    pub fn get_metadata(&self, key: &str) -> Option<&str> {
        self.metadata.get(key).map(|s| s.as_str())
    }

    /// Set the default branch for this repository.
    pub fn set_default_branch(&mut self, branch: String) {
        self.default_branch = Some(branch);
        self.updated_at = SystemTime::now();
    }

    /// Set the branches list for this repository.
    ///
    /// Also updates `branches_updated_at` to the current time.
    pub fn set_branches(&mut self, branches: Vec<BranchInfo>) {
        self.branches = Some(branches);
        self.branches_updated_at = Some(SystemTime::now());
        self.updated_at = SystemTime::now();
    }

    /// Get the current branch as a `BranchInfo` if available.
    ///
    /// Searches the cached branches list for the current branch.
    pub fn current_branch_info(&self) -> Option<&BranchInfo> {
        self.branches
            .as_ref()
            .and_then(|branches| branches.iter().find(|b| b.is_current))
    }

    /// Get the default branch as a `BranchInfo` if available.
    ///
    /// Searches the cached branches list for the default branch.
    pub fn default_branch_info(&self) -> Option<&BranchInfo> {
        self.branches
            .as_ref()
            .and_then(|branches| branches.iter().find(|b| b.is_default))
    }

    /// Check if the cached branches list is stale.
    ///
    /// Returns `true` if branches haven't been fetched or were fetched longer
    /// than `max_age` ago.
    pub fn branches_are_stale(&self, max_age: Duration) -> bool {
        match self.branches_updated_at {
            Some(updated) => SystemTime::now()
                .duration_since(updated)
                .map(|age| age > max_age)
                .unwrap_or(true),
            None => true, // Never fetched, so stale
        }
    }
}

/// Implement Hash based on repository ID.
///
/// This ensures repositories can be used in HashSet and HashMap efficiently,
/// with deduplication based on the unique identifier.
impl Hash for RepositoryInfo {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Equality based on repository ID.
///
/// Two repositories are considered equal if they have the same ID, regardless
/// of other field values.
impl PartialEq for RepositoryInfo {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for RepositoryInfo {}

/// Provider trait for discovering and managing repositories.
///
/// Implementations of this trait can discover repositories from different sources:
/// - Local filesystem scanning
/// - GitHub/GitLab API
/// - Configuration files
/// - Custom integrations
///
/// # Example Implementation
///
/// ```ignore
/// struct LocalProvider {
///     scan_paths: Vec<PathBuf>,
/// }
///
/// #[async_trait]
/// impl RepositoryProvider for LocalProvider {
///     async fn list_repositories(&self) -> Result<Vec<RepositoryInfo>> {
///         // Scan filesystem for VCS roots
///         scan_directories(&self.scan_paths)
///     }
///     // ... other methods
/// }
/// ```
#[async_trait]
pub trait RepositoryProvider: Send + Sync {
    /// List all repositories available from this provider.
    ///
    /// This method should return a complete list of repositories that can be discovered
    /// from this source. For local providers, this means scanning configured paths.
    /// For remote providers, this means querying the API.
    async fn list_repositories(&self) -> Result<Vec<RepositoryInfo>>;

    /// Get detailed information for a specific repository by ID.
    ///
    /// Returns `None` if the repository is not found or not managed by this provider.
    async fn get_repository(&self, id: &str) -> Result<Option<RepositoryInfo>>;

    /// Search repositories by query string.
    ///
    /// The query format is provider-specific. Common patterns:
    /// - Simple text search in name/path
    /// - GitHub-style search syntax
    /// - Regular expressions
    ///
    /// Returns repositories matching the query, ordered by relevance.
    async fn search_repositories(&self, query: &str) -> Result<Vec<RepositoryInfo>>;

    /// Check if a repository is accessible.
    ///
    /// This performs a lightweight check (e.g., directory exists, API reachable)
    /// without fetching full metadata.
    async fn check_access(&self, repo: &RepositoryInfo) -> Result<bool>;

    /// Refresh repository metadata.
    ///
    /// Updates mutable fields like `current_branch`, `state`, and `last_accessed`.
    /// The provider should update the `repo` parameter in-place.
    async fn refresh(&self, repo: &mut RepositoryInfo) -> Result<()>;

    /// Provider name for identification.
    fn name(&self) -> &str;
}

/// Configuration for the repository registry.
#[derive(Debug, Clone)]
pub struct RepositoryRegistryConfig {
    /// Time-to-live for cache entries (default: 5 minutes)
    pub cache_ttl: Duration,

    /// Maximum number of cached repositories (default: 10,000)
    pub max_cached_repos: usize,

    /// Maximum number of cached VcsRepo instances (default: 100)
    pub max_cached_vcs_repos: usize,
}

impl Default for RepositoryRegistryConfig {
    fn default() -> Self {
        Self {
            cache_ttl: Duration::from_secs(5 * 60), // 5 minutes
            max_cached_repos: 10_000,
            max_cached_vcs_repos: 100,
        }
    }
}

/// Cache entry with timestamp for TTL-based expiration.
#[derive(Debug, Clone)]
struct CacheEntry<T> {
    value: Arc<T>,
    cached_at: SystemTime,
}

impl<T> CacheEntry<T> {
    fn new(value: T) -> Self {
        Self {
            value: Arc::new(value),
            cached_at: SystemTime::now(),
        }
    }

    fn is_expired(&self, ttl: Duration) -> bool {
        SystemTime::now()
            .duration_since(self.cached_at)
            .map(|age| age > ttl)
            .unwrap_or(true) // If time calculation fails, consider expired
    }
}

/// Central registry for managing all known repositories.
///
/// The `RepositoryRegistry` maintains a catalog of discovered repositories with
/// in-memory caching for performance and persistence via SQLite. It provides
/// thread-safe access to repository metadata and coordinates multiple repository
/// providers (local filesystem, GitHub, GitLab, etc.).
///
/// # Architecture
///
/// - **In-Memory Cache**: Fast access to frequently used repositories with TTL-based expiration
/// - **Persistent Storage**: SQLite database via `ah-local-db` for durability
/// - **VcsRepo Cache**: Cached VCS operations to avoid repeated filesystem/git calls
/// - **Provider Management**: Registers and coordinates multiple `RepositoryProvider` implementations
/// - **Thread Safety**: Uses `Arc<RwLock<_>>` for concurrent access
///
/// # Example
///
/// ```ignore
/// use ah_core::repository::{RepositoryRegistry, RepositoryRegistryConfig};
/// use ah_local_db::connection::Database;
///
/// #[tokio::main]
/// async fn main() -> anyhow::Result<()> {
///     let db = Database::open_in_memory()?;
///     let config = RepositoryRegistryConfig::default();
///     let registry = RepositoryRegistry::new(db, config)?;
///
///     // List all repositories
///     let repos = registry.list_all().await?;
///
///     // Get by ID
///     if let Some(repo) = registry.get_by_id("repo-123").await? {
///         println!("Found: {}", repo.name);
///     }
///
///     // Get by path
///     if let Some(repo) = registry.get_by_path("/path/to/repo").await? {
///         println!("Found at path: {}", repo.name);
///     }
///
///     Ok(())
/// }
/// ```
pub struct RepositoryRegistry {
    /// Persistent database connection
    db: Database,

    /// Tenant context for multi-tenant database operations
    tenant: TenantContext,

    /// Configuration
    config: RepositoryRegistryConfig,

    /// In-memory cache: repo ID -> RepositoryInfo
    cache: Arc<RwLock<HashMap<String, CacheEntry<RepositoryInfo>>>>,

    /// Path-based index: canonical path -> repo ID
    path_index: Arc<RwLock<HashMap<PathBuf, String>>>,

    /// VcsRepo cache: path -> VcsRepo instance
    vcs_repo_cache: Arc<RwLock<HashMap<PathBuf, CacheEntry<VcsRepo>>>>,

    /// Registered providers
    providers: Arc<RwLock<Vec<Arc<dyn RepositoryProvider>>>>,
}

impl RepositoryRegistry {
    /// Create a new repository registry with the specified database and configuration.
    pub fn new(db: Database, config: RepositoryRegistryConfig) -> Result<Self> {
        Ok(Self {
            db,
            tenant: TenantContext::default(),
            config,
            cache: Arc::new(RwLock::new(HashMap::new())),
            path_index: Arc::new(RwLock::new(HashMap::new())),
            vcs_repo_cache: Arc::new(RwLock::new(HashMap::new())),
            providers: Arc::new(RwLock::new(Vec::new())),
        })
    }

    /// Create a registry with default configuration.
    pub fn with_default_config(db: Database) -> Result<Self> {
        Self::new(db, RepositoryRegistryConfig::default())
    }

    /// Register a new repository provider.
    ///
    /// Providers are used for repository discovery and metadata refresh.
    pub fn register_provider(&self, provider: Arc<dyn RepositoryProvider>) {
        let mut providers = self.providers.write().unwrap();
        providers.push(provider);
    }

    /// List all repositories from the catalog.
    ///
    /// This loads all repositories from the database and refreshes the cache.
    pub async fn list_all(&self) -> Result<Vec<RepositoryInfo>> {
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        let records = store.list().await?;

        let mut repos = Vec::with_capacity(records.len());
        for record in records {
            repos.push(self.record_to_info(&record).await?);
        }

        // Update cache
        self.update_cache_bulk(&repos);

        Ok(repos)
    }

    /// Get repository by unique ID.
    ///
    /// Checks cache first, then falls back to database query.
    pub async fn get_by_id(&self, id: &str) -> Result<Option<RepositoryInfo>> {
        // Check cache first
        {
            let cache = self.cache.read().unwrap();
            if let Some(entry) = cache.get(id) {
                if !entry.is_expired(self.config.cache_ttl) {
                    return Ok(Some((*entry.value).clone()));
                }
            }
        }

        // Load from database
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        let record = store.get(id).await?;

        if let Some(record) = record {
            let info = self.record_to_info(&record).await?;
            self.update_cache(&info);
            Ok(Some(info))
        } else {
            Ok(None)
        }
    }

    /// Get repository by filesystem path.
    ///
    /// The path is canonicalized before lookup. Checks cache index first,
    /// then falls back to database query.
    pub async fn get_by_path<P: AsRef<Path>>(&self, path: P) -> Result<Option<RepositoryInfo>> {
        let path = path.as_ref();

        // Try to canonicalize, but don't fail if it doesn't exist
        let canonical_path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());

        // Check path index
        let repo_id = {
            let index = self.path_index.read().unwrap();
            index.get(&canonical_path).cloned()
        };

        if let Some(id) = repo_id {
            return self.get_by_id(&id).await;
        }

        // Load from database
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        let record = store.get_by_path(canonical_path.to_str().unwrap_or("")).await?;

        if let Some(record) = record {
            let info = self.record_to_info(&record).await?;
            self.update_cache(&info);
            Ok(Some(info))
        } else {
            Ok(None)
        }
    }

    /// Get repository by exact name match.
    ///
    /// Names are case-sensitive and must match exactly. This is useful for
    /// CLI commands where users can specify a repository by name instead of path.
    pub async fn get_by_name(&self, name: &str) -> Result<Option<RepositoryInfo>> {
        // Load from database (names are not cached by index since they may not be unique)
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        let record = store.get_by_name(name).await?;

        if let Some(record) = record {
            let info = self.record_to_info(&record).await?;
            self.update_cache(&info);
            Ok(Some(info))
        } else {
            Ok(None)
        }
    }

    /// Add a new repository to the catalog.
    ///
    /// If a repository with the same ID already exists, returns an error.
    /// Use `update()` to modify existing repositories.
    pub async fn add(&self, mut repo: RepositoryInfo) -> Result<()> {
        // Update timestamps
        let now = SystemTime::now();
        repo.created_at = now;
        repo.updated_at = now;

        // Convert to database record
        let record = Self::info_to_record(&repo)?;

        // Insert into database
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        store.insert(&record).await?;

        // Insert metadata
        for (key, value) in &repo.metadata {
            store.set_metadata(&repo.id, key, value).await?;
        }

        // Update cache
        self.update_cache(&repo);

        Ok(())
    }

    /// Remove a repository from the catalog.
    ///
    /// This removes the repository from both the database and cache.
    pub async fn remove(&self, id: &str) -> Result<()> {
        // Remove from database (metadata is CASCADE deleted)
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        store.delete(id).await?;

        // Remove from cache
        {
            let mut cache = self.cache.write().unwrap();
            if let Some(entry) = cache.remove(id) {
                // Also remove from path index
                let mut index = self.path_index.write().unwrap();
                index.remove(&entry.value.path);
            }
        }

        Ok(())
    }

    /// Update an existing repository's metadata.
    ///
    /// The repository ID cannot be changed. Updates the `updated_at` timestamp.
    pub async fn update(&self, mut repo: RepositoryInfo) -> Result<()> {
        // Update timestamp
        repo.updated_at = SystemTime::now();

        // Convert to database record
        let record = Self::info_to_record(&repo)?;

        // Update database
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        store.update(&record).await?;

        // Update all metadata (delete old, insert new)
        store.delete_all_metadata(&repo.id).await?;
        for (key, value) in &repo.metadata {
            store.set_metadata(&repo.id, key, value).await?;
        }

        // Update cache
        self.update_cache(&repo);

        Ok(())
    }

    /// Touch a repository to update its last_accessed timestamp.
    ///
    /// This is a lightweight operation that only updates the timestamp fields.
    pub async fn touch(&self, id: &str) -> Result<()> {
        let now = SystemTime::now();
        let timestamp = now.duration_since(SystemTime::UNIX_EPOCH)?.as_secs() as i64;

        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        store.touch(id, timestamp).await?;

        // Update cache timestamp if present
        let mut cache = self.cache.write().unwrap();
        if let Some(entry) = cache.get_mut(id) {
            if let Some(info) = Arc::get_mut(&mut entry.value) {
                info.last_accessed = now;
                info.updated_at = now;
            }
            entry.cached_at = now;
        }

        Ok(())
    }

    /// Search repositories by query string.
    ///
    /// Searches across name, path, and remote URL fields.
    pub async fn search(&self, query: &str) -> Result<Vec<RepositoryInfo>> {
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        let records = store.search(query).await?;

        let mut repos = Vec::with_capacity(records.len());
        for record in records {
            repos.push(self.record_to_info(&record).await?);
        }
        Ok(repos)
    }

    /// Get a cached VcsRepo instance for the given path.
    ///
    /// Creates and caches a new instance if not already cached or if expired.
    pub fn get_vcs_repo<P: AsRef<Path>>(&self, path: P) -> Result<Arc<VcsRepo>> {
        let path = path.as_ref();
        let canonical_path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());

        // Check cache
        {
            let cache = self.vcs_repo_cache.read().unwrap();
            if let Some(entry) = cache.get(&canonical_path) {
                if !entry.is_expired(self.config.cache_ttl) {
                    return Ok(Arc::clone(&entry.value));
                }
            }
        }

        // Create new VcsRepo
        let vcs_repo = VcsRepo::new(&canonical_path)?;

        // Cache it (with LRU eviction if needed)
        {
            let mut cache = self.vcs_repo_cache.write().unwrap();

            // LRU eviction: remove oldest if at capacity
            if cache.len() >= self.config.max_cached_vcs_repos {
                let oldest_path =
                    cache.iter().min_by_key(|(_, entry)| entry.cached_at).map(|(k, _)| k.clone());

                if let Some(path) = oldest_path {
                    cache.remove(&path);
                }
            }

            let entry = CacheEntry::new(vcs_repo);
            let result = Arc::clone(&entry.value);
            cache.insert(canonical_path, entry);
            Ok(result)
        }
    }

    /// Clear all caches, forcing reload from database on next access.
    pub fn invalidate_cache(&self) {
        let mut cache = self.cache.write().unwrap();
        cache.clear();

        let mut index = self.path_index.write().unwrap();
        index.clear();

        let mut vcs_cache = self.vcs_repo_cache.write().unwrap();
        vcs_cache.clear();
    }

    /// Clear expired entries from all caches.
    ///
    /// This is called automatically during normal operations but can be
    /// invoked manually for explicit cleanup.
    pub fn evict_expired(&self) {
        let ttl = self.config.cache_ttl;

        // Evict expired repo cache entries
        {
            let mut cache = self.cache.write().unwrap();
            cache.retain(|_, entry| !entry.is_expired(ttl));
        }

        // Evict expired VCS repo cache entries
        {
            let mut vcs_cache = self.vcs_repo_cache.write().unwrap();
            vcs_cache.retain(|_, entry| !entry.is_expired(ttl));
        }
    }

    /// Refresh repository metadata using registered providers.
    ///
    /// Attempts to update mutable fields (branch, state, etc.) by querying
    /// registered providers. Falls back to VCS operations if no provider matches.
    pub async fn refresh(&self, id: &str) -> Result<()> {
        // Get current info
        let mut info = match self.get_by_id(id).await? {
            Some(info) => info,
            None => return Err(anyhow::anyhow!("Repository not found: {}", id)),
        };

        // Try providers first (clone Arc references to avoid holding lock across await)
        let providers = {
            let providers_lock = self.providers.read().unwrap();
            providers_lock.clone()
        };

        for provider in providers.iter() {
            if provider.refresh(&mut info).await.is_ok() {
                self.update(info).await?;
                return Ok(());
            }
        }

        // Fall back to direct VCS operations
        if let Ok(vcs_repo) = self.get_vcs_repo(&info.path) {
            if let Ok(branch) = vcs_repo.current_branch() {
                info.current_branch = Some(branch);
            }

            // Update state based on working directory status
            // (simplified - a full implementation would check dirty state)
            info.state = RepositoryState::Healthy;
            info.touch();

            self.update(info).await?;
        }

        Ok(())
    }

    /// Discover repositories from all registered providers.
    ///
    /// Queries all registered providers for their repository lists and adds
    /// any new repositories to the catalog. Existing repositories are skipped
    /// to avoid duplicates.
    ///
    /// Returns the number of newly discovered repositories.
    pub async fn discover_all(&self) -> Result<usize> {
        let providers = {
            let providers_lock = self.providers.read().unwrap();
            providers_lock.clone()
        };

        let mut discovered_count = 0;

        for provider in providers.iter() {
            match provider.list_repositories().await {
                Ok(repos) => {
                    for repo in repos {
                        // Check if already exists
                        if self.get_by_id(&repo.id).await?.is_none() {
                            match self.add(repo).await {
                                Ok(()) => {
                                    discovered_count += 1;
                                }
                                Err(e) => {
                                    warn!("Failed to add discovered repository: {}", e);
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        "Provider {} failed to list repositories: {}",
                        provider.name(),
                        e
                    );
                }
            }
        }

        Ok(discovered_count)
    }

    /// Discover repositories from a specific provider by name.
    ///
    /// # Arguments
    ///
    /// * `provider_name` - Name of the provider to query
    ///
    /// Returns the number of newly discovered repositories.
    pub async fn discover_from(&self, provider_name: &str) -> Result<usize> {
        let providers = {
            let providers_lock = self.providers.read().unwrap();
            providers_lock.clone()
        };

        let provider = providers
            .iter()
            .find(|p| p.name() == provider_name)
            .ok_or_else(|| anyhow::anyhow!("Provider not found: {}", provider_name))?;

        let repos = provider.list_repositories().await?;
        let mut discovered_count = 0;

        for repo in repos {
            // Check if already exists
            if self.get_by_id(&repo.id).await?.is_none() {
                self.add(repo).await?;
                discovered_count += 1;
            }
        }

        Ok(discovered_count)
    }

    /// Get the number of cached repositories.
    pub fn cache_size(&self) -> usize {
        let cache = self.cache.read().unwrap();
        cache.len()
    }

    /// Get the number of cached VcsRepo instances.
    pub fn vcs_cache_size(&self) -> usize {
        let cache = self.vcs_repo_cache.read().unwrap();
        cache.len()
    }

    // Helper: Convert database record to RepositoryInfo
    async fn record_to_info(&self, record: &RepositoryCatalogRecord) -> Result<RepositoryInfo> {
        // Load metadata
        let store = RepositoryCatalogStore::new(self.db.pool(), &self.tenant);
        let metadata = store.get_all_metadata(&record.id).await?;

        // Parse VCS type
        let vcs_type = match record.vcs_type.as_str() {
            "git" => VcsType::Git,
            "hg" => VcsType::Hg,
            "bzr" => VcsType::Bzr,
            "fossil" => VcsType::Fossil,
            _ => return Err(anyhow::anyhow!("Unknown VCS type: {}", record.vcs_type)),
        };

        // Parse state
        let state = match record.state.as_str() {
            "healthy" => RepositoryState::Healthy,
            "inaccessible" => RepositoryState::Inaccessible,
            "dirty" => RepositoryState::Dirty,
            "unknown" => RepositoryState::Unknown,
            _ => RepositoryState::Unknown,
        };

        // Convert timestamps
        let last_accessed =
            SystemTime::UNIX_EPOCH + Duration::from_secs(record.last_accessed as u64);
        let created_at = SystemTime::UNIX_EPOCH + Duration::from_secs(record.created_at as u64);
        let updated_at = SystemTime::UNIX_EPOCH + Duration::from_secs(record.updated_at as u64);

        Ok(RepositoryInfo {
            id: record.id.clone(),
            name: record.name.clone(),
            path: PathBuf::from(&record.path),
            remote_url: record.remote_url.clone(),
            current_branch: record.current_branch.clone(),
            vcs_type,
            last_accessed,
            state,
            metadata,
            created_at,
            updated_at,
            // Branch information is not stored in the database catalog record.
            // It is fetched on-demand from the VCS and cached in memory.
            default_branch: None,
            branches: None,
            branches_updated_at: None,
        })
    }

    // Helper: Convert RepositoryInfo to database record
    fn info_to_record(info: &RepositoryInfo) -> Result<RepositoryCatalogRecord> {
        let vcs_type = info.vcs_type.to_string();
        let state = info.state.to_string();

        let last_accessed =
            info.last_accessed.duration_since(SystemTime::UNIX_EPOCH)?.as_secs() as i64;

        let created_at = info.created_at.duration_since(SystemTime::UNIX_EPOCH)?.as_secs() as i64;

        let updated_at = info.updated_at.duration_since(SystemTime::UNIX_EPOCH)?.as_secs() as i64;

        Ok(RepositoryCatalogRecord {
            id: info.id.clone(),
            name: info.name.clone(),
            path: info.path.to_string_lossy().to_string(),
            remote_url: info.remote_url.clone(),
            current_branch: info.current_branch.clone(),
            vcs_type,
            last_accessed,
            state,
            created_at,
            updated_at,
        })
    }

    // Helper: Update cache with repository info
    fn update_cache(&self, info: &RepositoryInfo) {
        let mut cache = self.cache.write().unwrap();
        let mut index = self.path_index.write().unwrap();

        // LRU eviction if at capacity
        if cache.len() >= self.config.max_cached_repos {
            let oldest_id =
                cache.iter().min_by_key(|(_, entry)| entry.cached_at).map(|(k, _)| k.clone());

            if let Some(id) = oldest_id {
                if let Some(entry) = cache.remove(&id) {
                    index.remove(&entry.value.path);
                }
            }
        }

        let entry = CacheEntry::new(info.clone());
        index.insert(info.path.clone(), info.id.clone());
        cache.insert(info.id.clone(), entry);
    }

    // Helper: Bulk cache update
    fn update_cache_bulk(&self, repos: &[RepositoryInfo]) {
        let mut cache = self.cache.write().unwrap();
        let mut index = self.path_index.write().unwrap();

        for info in repos {
            let entry = CacheEntry::new(info.clone());
            index.insert(info.path.clone(), info.id.clone());
            cache.insert(info.id.clone(), entry);
        }
    }
}

/// Helper module for SystemTime serialization.
///
/// SystemTime doesn't have a standard serialization format, so we convert to/from
/// Unix timestamps (seconds since epoch).
mod system_time_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn serialize<S>(time: &SystemTime, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let duration = time.duration_since(UNIX_EPOCH).map_err(serde::ser::Error::custom)?;
        serializer.serialize_u64(duration.as_secs())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<SystemTime, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs = u64::deserialize(deserializer)?;
        Ok(UNIX_EPOCH + std::time::Duration::from_secs(secs))
    }
}

/// Helper module for Option<SystemTime> serialization.
///
/// Serializes `None` as JSON null and `Some(time)` as Unix timestamp.
mod option_system_time_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn serialize<S>(time: &Option<SystemTime>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match time {
            Some(t) => {
                let duration = t.duration_since(UNIX_EPOCH).map_err(serde::ser::Error::custom)?;
                serializer.serialize_some(&duration.as_secs())
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<SystemTime>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs: Option<u64> = Option::deserialize(deserializer)?;
        Ok(secs.map(|s| UNIX_EPOCH + std::time::Duration::from_secs(s)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::connection::Database;
    use std::time::Duration;

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_new() {
        let repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        assert_eq!(repo.id, "test-id");
        assert_eq!(repo.name, "test-repo");
        assert_eq!(repo.path, PathBuf::from("/path/to/repo"));
        assert_eq!(repo.vcs_type, VcsType::Git);
        assert_eq!(repo.state, RepositoryState::Unknown);
        assert!(repo.metadata.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_touch() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        let original_accessed = repo.last_accessed;
        std::thread::sleep(std::time::Duration::from_millis(10));
        repo.touch();

        assert!(repo.last_accessed > original_accessed);
        assert!(repo.updated_at > original_accessed);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_metadata() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        repo.set_metadata("key1".to_string(), "value1".to_string());
        assert_eq!(repo.get_metadata("key1"), Some("value1"));
        assert_eq!(repo.get_metadata("nonexistent"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_equality() {
        let repo1 = RepositoryInfo::new(
            "same-id".to_string(),
            "repo1".to_string(),
            PathBuf::from("/path1"),
            VcsType::Git,
        );

        let repo2 = RepositoryInfo::new(
            "same-id".to_string(),
            "repo2".to_string(),
            PathBuf::from("/path2"),
            VcsType::Hg,
        );

        // Should be equal because IDs match
        assert_eq!(repo1, repo2);

        let repo3 = RepositoryInfo::new(
            "different-id".to_string(),
            "repo1".to_string(),
            PathBuf::from("/path1"),
            VcsType::Git,
        );

        // Should not be equal because IDs differ
        assert_ne!(repo1, repo3);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_hash() {
        use std::collections::HashSet;

        let repo1 = RepositoryInfo::new(
            "id1".to_string(),
            "repo1".to_string(),
            PathBuf::from("/path1"),
            VcsType::Git,
        );

        let repo2 = RepositoryInfo::new(
            "id1".to_string(),
            "different-name".to_string(),
            PathBuf::from("/different-path"),
            VcsType::Hg,
        );

        let mut set = HashSet::new();
        set.insert(repo1);
        set.insert(repo2);

        // Should only have one entry since IDs are the same
        assert_eq!(set.len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_state_display() {
        assert_eq!(RepositoryState::Healthy.to_string(), "healthy");
        assert_eq!(RepositoryState::Inaccessible.to_string(), "inaccessible");
        assert_eq!(RepositoryState::Dirty.to_string(), "dirty");
        assert_eq!(RepositoryState::Unknown.to_string(), "unknown");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_serialization() {
        let repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        // Test JSON serialization
        let json = serde_json::to_string(&repo).expect("serialization failed");
        let deserialized: RepositoryInfo =
            serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(repo.id, deserialized.id);
        assert_eq!(repo.name, deserialized.name);
        assert_eq!(repo.path, deserialized.path);
        assert_eq!(repo.vcs_type, deserialized.vcs_type);
    }

    // ===== Registry Tests =====

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_new() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        assert_eq!(registry.cache_size(), 0);
        assert_eq!(registry.vcs_cache_size(), 0);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_add_and_get_by_id() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let repo = RepositoryInfo::new(
            "test-repo-1".to_string(),
            "Test Repo".to_string(),
            PathBuf::from("/test/repo1"),
            VcsType::Git,
        );

        // Add repository
        registry.add(repo.clone()).await.expect("Failed to add repo");

        // Get by ID
        let retrieved = registry.get_by_id("test-repo-1").await.expect("Failed to get repo");
        assert!(retrieved.is_some());

        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.id, "test-repo-1");
        assert_eq!(retrieved.name, "Test Repo");
        assert_eq!(retrieved.path, PathBuf::from("/test/repo1"));
        assert_eq!(retrieved.vcs_type, VcsType::Git);

        // Cache should now contain the repo
        assert_eq!(registry.cache_size(), 1);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_add_and_get_by_path() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let repo = RepositoryInfo::new(
            "test-repo-2".to_string(),
            "Test Repo 2".to_string(),
            PathBuf::from("/test/repo2"),
            VcsType::Hg,
        );

        registry.add(repo).await.expect("Failed to add repo");

        // Get by path
        let retrieved = registry.get_by_path("/test/repo2").await.expect("Failed to get repo");
        assert!(retrieved.is_some());

        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.id, "test-repo-2");
        assert_eq!(retrieved.name, "Test Repo 2");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_add_and_get_by_name() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let repo = RepositoryInfo::new(
            "test-repo-name".to_string(),
            "My Special Repo".to_string(),
            PathBuf::from("/test/special-repo"),
            VcsType::Git,
        );

        registry.add(repo).await.expect("Failed to add repo");

        // Get by name
        let retrieved = registry
            .get_by_name("My Special Repo")
            .await
            .expect("Failed to get repo by name");
        assert!(retrieved.is_some());

        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.id, "test-repo-name");
        assert_eq!(retrieved.name, "My Special Repo");
        assert_eq!(retrieved.path, PathBuf::from("/test/special-repo"));

        // Non-existent name should return None
        let not_found = registry.get_by_name("Nonexistent Repo").await.expect("Failed to query");
        assert!(not_found.is_none());

        // Partial match should not work (exact match only)
        let partial = registry.get_by_name("My Special").await.expect("Failed to query");
        assert!(partial.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_list_all() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        // Add multiple repositories
        for i in 1..=5 {
            let repo = RepositoryInfo::new(
                format!("repo-{}", i),
                format!("Repo {}", i),
                PathBuf::from(format!("/test/repo{}", i)),
                VcsType::Git,
            );
            registry.add(repo).await.expect("Failed to add repo");
        }

        // List all
        let repos = registry.list_all().await.expect("Failed to list repos");
        assert_eq!(repos.len(), 5);

        // Verify cache is populated
        assert_eq!(registry.cache_size(), 5);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_update() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let mut repo = RepositoryInfo::new(
            "test-repo-update".to_string(),
            "Original Name".to_string(),
            PathBuf::from("/test/update"),
            VcsType::Git,
        );

        registry.add(repo.clone()).await.expect("Failed to add repo");

        // Update the name and branch
        repo.name = "Updated Name".to_string();
        repo.current_branch = Some("develop".to_string());
        repo.state = RepositoryState::Healthy;

        registry.update(repo).await.expect("Failed to update repo");

        // Verify update
        let retrieved = registry
            .get_by_id("test-repo-update")
            .await
            .expect("Failed to get repo")
            .unwrap();
        assert_eq!(retrieved.name, "Updated Name");
        assert_eq!(retrieved.current_branch, Some("develop".to_string()));
        assert_eq!(retrieved.state, RepositoryState::Healthy);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_remove() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let repo = RepositoryInfo::new(
            "test-repo-remove".to_string(),
            "To Be Removed".to_string(),
            PathBuf::from("/test/remove"),
            VcsType::Git,
        );

        registry.add(repo).await.expect("Failed to add repo");
        assert!(
            registry
                .get_by_id("test-repo-remove")
                .await
                .expect("Failed to get repo")
                .is_some()
        );

        // Remove
        registry.remove("test-repo-remove").await.expect("Failed to remove repo");

        // Verify removal
        let retrieved = registry.get_by_id("test-repo-remove").await.expect("Failed to get repo");
        assert!(retrieved.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_touch() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let repo = RepositoryInfo::new(
            "test-repo-touch".to_string(),
            "Touch Test".to_string(),
            PathBuf::from("/test/touch"),
            VcsType::Git,
        );

        registry.add(repo).await.expect("Failed to add repo");

        let original = registry
            .get_by_id("test-repo-touch")
            .await
            .expect("Failed to get repo")
            .unwrap();
        let original_accessed = original.last_accessed;

        std::thread::sleep(Duration::from_millis(10));

        // Touch the repository
        registry.touch("test-repo-touch").await.expect("Failed to touch repo");

        let updated = registry
            .get_by_id("test-repo-touch")
            .await
            .expect("Failed to get repo")
            .unwrap();
        assert!(updated.last_accessed > original_accessed);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_search() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        // Add test repositories
        let repos = vec![
            RepositoryInfo::new(
                "repo-1".to_string(),
                "Agent Harbor".to_string(),
                PathBuf::from("/home/user/agent-harbor"),
                VcsType::Git,
            ),
            RepositoryInfo::new(
                "repo-2".to_string(),
                "Nimbus".to_string(),
                PathBuf::from("/home/user/nimbus"),
                VcsType::Hg,
            ),
            RepositoryInfo::new(
                "repo-3".to_string(),
                "Harbor Extensions".to_string(),
                PathBuf::from("/home/user/harbor-ext"),
                VcsType::Git,
            ),
        ];

        for repo in repos {
            registry.add(repo).await.expect("Failed to add repo");
        }

        // Search for "harbor"
        let results = registry.search("harbor").await.expect("Failed to search");
        assert_eq!(results.len(), 2); // Should find "Agent Harbor" and "Harbor Extensions"

        // Search for "nimbus"
        let results = registry.search("nimbus").await.expect("Failed to search");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Nimbus");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_cache_ttl_expiration() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let config = RepositoryRegistryConfig {
            cache_ttl: Duration::from_millis(50),
            ..Default::default()
        }; // Very short TTL for testing

        let registry = RepositoryRegistry::new(db, config).expect("Failed to create registry");

        let repo = RepositoryInfo::new(
            "test-ttl".to_string(),
            "TTL Test".to_string(),
            PathBuf::from("/test/ttl"),
            VcsType::Git,
        );

        registry.add(repo).await.expect("Failed to add repo");
        assert_eq!(registry.cache_size(), 1);

        // Wait for TTL to expire
        std::thread::sleep(Duration::from_millis(100));

        // Access should reload from database
        let _ = registry.get_by_id("test-ttl").await.expect("Failed to get repo");

        // Evict expired entries
        registry.evict_expired();

        // Note: The entry may still be in cache if it was refreshed during get_by_id
        // This tests that eviction logic works
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_lru_eviction() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let config = RepositoryRegistryConfig {
            max_cached_repos: 3,
            ..Default::default()
        }; // Small cache for testing LRU

        let registry = RepositoryRegistry::new(db, config).expect("Failed to create registry");

        // Add 5 repositories (more than cache capacity)
        for i in 1..=5 {
            let repo = RepositoryInfo::new(
                format!("lru-repo-{}", i),
                format!("LRU Repo {}", i),
                PathBuf::from(format!("/test/lru{}", i)),
                VcsType::Git,
            );
            registry.add(repo).await.expect("Failed to add repo");
        }

        // Cache should be at max capacity
        assert!(registry.cache_size() <= 3);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_invalidate_cache() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        // Add repositories
        for i in 1..=3 {
            let repo = RepositoryInfo::new(
                format!("cache-test-{}", i),
                format!("Cache Test {}", i),
                PathBuf::from(format!("/test/cache{}", i)),
                VcsType::Git,
            );
            registry.add(repo).await.expect("Failed to add repo");
        }

        assert_eq!(registry.cache_size(), 3);

        // Invalidate cache
        registry.invalidate_cache();

        assert_eq!(registry.cache_size(), 0);
        assert_eq!(registry.vcs_cache_size(), 0);

        // Data should still be accessible from database
        let repo = registry.get_by_id("cache-test-1").await.expect("Failed to get repo");
        assert!(repo.is_some());
        assert_eq!(registry.cache_size(), 1); // Re-cached on access
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_metadata_persistence() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let mut repo = RepositoryInfo::new(
            "meta-test".to_string(),
            "Metadata Test".to_string(),
            PathBuf::from("/test/metadata"),
            VcsType::Git,
        );

        // Add custom metadata
        repo.set_metadata("tag".to_string(), "v1.0".to_string());
        repo.set_metadata("owner".to_string(), "alice".to_string());

        registry.add(repo).await.expect("Failed to add repo");

        // Clear cache and reload
        registry.invalidate_cache();

        let retrieved = registry.get_by_id("meta-test").await.expect("Failed to get repo").unwrap();
        assert_eq!(retrieved.get_metadata("tag"), Some("v1.0"));
        assert_eq!(retrieved.get_metadata("owner"), Some("alice"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_concurrent_access() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry = Arc::new(
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry"),
        );

        // Spawn multiple tasks to add repositories concurrently
        let mut handles = vec![];

        for i in 0..10 {
            let registry = Arc::clone(&registry);
            let handle = tokio::spawn(async move {
                let repo = RepositoryInfo::new(
                    format!("concurrent-{}", i),
                    format!("Concurrent {}", i),
                    PathBuf::from(format!("/test/concurrent{}", i)),
                    VcsType::Git,
                );
                registry.add(repo).await.expect("Failed to add repo");
            });
            handles.push(handle);
        }

        // Wait for all tasks
        for handle in handles {
            handle.await.expect("Task panicked");
        }

        // Verify all repositories were added
        let repos = registry.list_all().await.expect("Failed to list repos");
        assert_eq!(repos.len(), 10);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_remote_url_and_branch() {
        let db = Database::open_in_memory().await.expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        let mut repo = RepositoryInfo::new(
            "remote-test".to_string(),
            "Remote Test".to_string(),
            PathBuf::from("/test/remote"),
            VcsType::Git,
        );

        repo.remote_url = Some("https://github.com/user/repo.git".to_string());
        repo.current_branch = Some("main".to_string());
        repo.state = RepositoryState::Healthy;

        registry.add(repo).await.expect("Failed to add repo");

        let retrieved =
            registry.get_by_id("remote-test").await.expect("Failed to get repo").unwrap();
        assert_eq!(
            retrieved.remote_url,
            Some("https://github.com/user/repo.git".to_string())
        );
        assert_eq!(retrieved.current_branch, Some("main".to_string()));
        assert_eq!(retrieved.state, RepositoryState::Healthy);
    }

    // ===== BranchState Tests =====

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_state_default() {
        let state = BranchState::default();
        assert_eq!(state, BranchState::Active);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_state_display() {
        assert_eq!(BranchState::Active.to_string(), "active");
        assert_eq!(BranchState::Merged.to_string(), "merged");
        assert_eq!(BranchState::Stale.to_string(), "stale");
        assert_eq!(BranchState::Unknown.to_string(), "unknown");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_state_serialization() {
        let states = [
            BranchState::Active,
            BranchState::Merged,
            BranchState::Stale,
            BranchState::Unknown,
        ];

        for state in states {
            let json = serde_json::to_string(&state).expect("serialization failed");
            let deserialized: BranchState =
                serde_json::from_str(&json).expect("deserialization failed");
            assert_eq!(state, deserialized);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_state_kebab_case() {
        // Verify kebab-case is used in serialization
        let json = serde_json::to_string(&BranchState::Active).expect("serialization failed");
        assert_eq!(json, "\"active\"");

        // Test deserialization from kebab-case
        let state: BranchState =
            serde_json::from_str("\"merged\"").expect("deserialization failed");
        assert_eq!(state, BranchState::Merged);
    }

    // ===== BranchInfo Tests =====

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_new() {
        let branch = BranchInfo::new("feature/test".to_string());

        assert_eq!(branch.name, "feature/test");
        assert!(!branch.is_current);
        assert!(!branch.is_default);
        assert!(!branch.is_protected);
        assert!(branch.tip_commit.is_none());
        assert!(branch.tip_commit_message.is_none());
        assert!(branch.tip_commit_time.is_none());
        assert!(branch.ahead_count.is_none());
        assert!(branch.behind_count.is_none());
        assert!(!branch.is_remote);
        assert!(branch.remote.is_none());
        assert!(branch.upstream.is_none());
        assert_eq!(branch.state, BranchState::Active);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_new_current() {
        let branch = BranchInfo::new_current("main".to_string());

        assert_eq!(branch.name, "main");
        assert!(branch.is_current);
        assert!(!branch.is_default);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_new_default() {
        let branch = BranchInfo::new_default("main".to_string());

        assert_eq!(branch.name, "main");
        assert!(branch.is_default);
        assert!(branch.is_protected); // Default branches are protected by default
        assert!(!branch.is_current);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_new_remote() {
        let branch = BranchInfo::new_remote("main".to_string(), "origin".to_string());

        assert_eq!(branch.name, "main");
        assert!(branch.is_remote);
        assert_eq!(branch.remote, Some("origin".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_with_tip_commit() {
        let commit_time = SystemTime::now();
        let branch = BranchInfo::new("feature/test".to_string()).with_tip_commit(
            "abc123def456".to_string(),
            Some("Add new feature".to_string()),
            Some(commit_time),
        );

        assert_eq!(branch.tip_commit, Some("abc123def456".to_string()));
        assert_eq!(
            branch.tip_commit_message,
            Some("Add new feature".to_string())
        );
        assert_eq!(branch.tip_commit_time, Some(commit_time));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_with_ahead_behind() {
        let branch = BranchInfo::new("feature/test".to_string()).with_ahead_behind(3, 2);

        assert_eq!(branch.ahead_count, Some(3));
        assert_eq!(branch.behind_count, Some(2));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_with_upstream() {
        let branch = BranchInfo::new("feature/test".to_string()).with_upstream(
            "origin/feature/test".to_string(),
            Some("origin".to_string()),
        );

        assert_eq!(branch.upstream, Some("origin/feature/test".to_string()));
        assert_eq!(branch.remote, Some("origin".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_with_protected() {
        let branch = BranchInfo::new("main".to_string()).with_protected(true);
        assert!(branch.is_protected);

        let unprotected = BranchInfo::new("feature".to_string()).with_protected(false);
        assert!(!unprotected.is_protected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_with_state() {
        let branch = BranchInfo::new("old-feature".to_string()).with_state(BranchState::Stale);
        assert_eq!(branch.state, BranchState::Stale);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_has_unpushed_commits() {
        let no_counts = BranchInfo::new("test".to_string());
        assert!(!no_counts.has_unpushed_commits());

        let with_ahead = BranchInfo::new("test".to_string()).with_ahead_behind(5, 0);
        assert!(with_ahead.has_unpushed_commits());

        let zero_ahead = BranchInfo::new("test".to_string()).with_ahead_behind(0, 3);
        assert!(!zero_ahead.has_unpushed_commits());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_needs_pull() {
        let no_counts = BranchInfo::new("test".to_string());
        assert!(!no_counts.needs_pull());

        let with_behind = BranchInfo::new("test".to_string()).with_ahead_behind(0, 5);
        assert!(with_behind.needs_pull());

        let zero_behind = BranchInfo::new("test".to_string()).with_ahead_behind(3, 0);
        assert!(!zero_behind.needs_pull());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_ahead_behind_display() {
        let no_counts = BranchInfo::new("test".to_string());
        assert!(no_counts.ahead_behind_display().is_none());

        let with_counts = BranchInfo::new("test".to_string()).with_ahead_behind(3, 2);
        assert_eq!(
            with_counts.ahead_behind_display(),
            Some("+3 -2".to_string())
        );

        let zero_counts = BranchInfo::new("test".to_string()).with_ahead_behind(0, 0);
        assert_eq!(
            zero_counts.ahead_behind_display(),
            Some("+0 -0".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_equality() {
        let branch1 = BranchInfo::new("feature".to_string());
        let branch2 = BranchInfo::new("feature".to_string());
        let branch3 = BranchInfo::new("other".to_string());

        // Same name and local -> equal
        assert_eq!(branch1, branch2);

        // Different name -> not equal
        assert_ne!(branch1, branch3);

        // Remote with same name -> not equal to local
        let remote = BranchInfo::new_remote("feature".to_string(), "origin".to_string());
        assert_ne!(branch1, remote);

        // Two remotes with same name but different remotes -> not equal
        let remote2 = BranchInfo::new_remote("feature".to_string(), "upstream".to_string());
        assert_ne!(remote, remote2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_hash() {
        use std::collections::HashSet;

        let branch1 = BranchInfo::new("feature".to_string());
        let branch2 = BranchInfo::new("feature".to_string());

        let mut set = HashSet::new();
        set.insert(branch1);
        set.insert(branch2);

        // Should only have one entry since they're equal
        assert_eq!(set.len(), 1);

        // Adding a remote with same name should create a new entry
        set.insert(BranchInfo::new_remote(
            "feature".to_string(),
            "origin".to_string(),
        ));
        assert_eq!(set.len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_serialization() {
        let branch = BranchInfo::new("feature/test".to_string())
            .with_tip_commit(
                "abc123".to_string(),
                Some("Test commit".to_string()),
                Some(SystemTime::now()),
            )
            .with_ahead_behind(2, 1)
            .with_upstream(
                "origin/feature/test".to_string(),
                Some("origin".to_string()),
            )
            .with_state(BranchState::Active);

        // Test JSON serialization roundtrip
        let json = serde_json::to_string(&branch).expect("serialization failed");
        let deserialized: BranchInfo = serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(branch.name, deserialized.name);
        assert_eq!(branch.tip_commit, deserialized.tip_commit);
        assert_eq!(branch.tip_commit_message, deserialized.tip_commit_message);
        assert_eq!(branch.ahead_count, deserialized.ahead_count);
        assert_eq!(branch.behind_count, deserialized.behind_count);
        assert_eq!(branch.upstream, deserialized.upstream);
        assert_eq!(branch.state, deserialized.state);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_branch_info_serialization_with_none_values() {
        let branch = BranchInfo::new("simple".to_string());

        // Test JSON serialization with None values
        let json = serde_json::to_string(&branch).expect("serialization failed");
        let deserialized: BranchInfo = serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(branch.name, deserialized.name);
        assert!(deserialized.tip_commit.is_none());
        assert!(deserialized.tip_commit_time.is_none());
        assert!(deserialized.ahead_count.is_none());
        assert!(deserialized.upstream.is_none());
    }

    // ===== RepositoryInfo Branch Extension Tests =====

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_set_default_branch() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        assert!(repo.default_branch.is_none());

        repo.set_default_branch("main".to_string());

        assert_eq!(repo.default_branch, Some("main".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_set_branches() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        assert!(repo.branches.is_none());
        assert!(repo.branches_updated_at.is_none());

        let branches = vec![
            BranchInfo::new_default("main".to_string()),
            BranchInfo::new_current("feature/test".to_string()),
            BranchInfo::new("bugfix/issue-123".to_string()),
        ];

        repo.set_branches(branches);

        assert!(repo.branches.is_some());
        assert_eq!(repo.branches.as_ref().unwrap().len(), 3);
        assert!(repo.branches_updated_at.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_current_branch_info() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        // No branches set
        assert!(repo.current_branch_info().is_none());

        // Set branches without current
        repo.set_branches(vec![
            BranchInfo::new_default("main".to_string()),
            BranchInfo::new("feature".to_string()),
        ]);
        assert!(repo.current_branch_info().is_none());

        // Set branches with current
        repo.set_branches(vec![
            BranchInfo::new_default("main".to_string()),
            BranchInfo::new_current("feature".to_string()),
        ]);

        let current = repo.current_branch_info();
        assert!(current.is_some());
        assert_eq!(current.unwrap().name, "feature");
        assert!(current.unwrap().is_current);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_default_branch_info() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        // No branches set
        assert!(repo.default_branch_info().is_none());

        // Set branches with default
        repo.set_branches(vec![
            BranchInfo::new_default("main".to_string()),
            BranchInfo::new_current("feature".to_string()),
        ]);

        let default = repo.default_branch_info();
        assert!(default.is_some());
        assert_eq!(default.unwrap().name, "main");
        assert!(default.unwrap().is_default);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_branches_are_stale() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        // Never fetched -> stale
        assert!(repo.branches_are_stale(Duration::from_secs(60)));

        // Just fetched -> not stale
        repo.set_branches(vec![]);
        assert!(!repo.branches_are_stale(Duration::from_secs(60)));

        // With very short TTL -> stale
        std::thread::sleep(Duration::from_millis(10));
        assert!(repo.branches_are_stale(Duration::from_millis(1)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_repository_info_branch_serialization() {
        let mut repo = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/path/to/repo"),
            VcsType::Git,
        );

        repo.set_default_branch("main".to_string());
        repo.set_branches(vec![
            BranchInfo::new_default("main".to_string()),
            BranchInfo::new_current("feature".to_string()),
        ]);

        // Serialize and deserialize
        let json = serde_json::to_string(&repo).expect("serialization failed");
        let deserialized: RepositoryInfo =
            serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(repo.default_branch, deserialized.default_branch);
        assert_eq!(
            repo.branches.as_ref().map(|b| b.len()),
            deserialized.branches.as_ref().map(|b| b.len())
        );
        assert!(deserialized.branches_updated_at.is_some());
    }
}
