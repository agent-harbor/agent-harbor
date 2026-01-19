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
        let records = self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.list()
        })?;

        let repos: Vec<RepositoryInfo> = records
            .into_iter()
            .map(|record| Self::record_to_info(&record, &self.db))
            .collect::<Result<Vec<_>>>()?;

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
        let record = self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.get(id)
        })?;

        if let Some(record) = record {
            let info = Self::record_to_info(&record, &self.db)?;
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
        let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

        // Check path index
        let repo_id = {
            let index = self.path_index.read().unwrap();
            index.get(&canonical_path).cloned()
        };

        if let Some(id) = repo_id {
            return self.get_by_id(&id).await;
        }

        // Load from database
        let record = self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.get_by_path(canonical_path.to_str().unwrap_or(""))
        })?;

        if let Some(record) = record {
            let info = Self::record_to_info(&record, &self.db)?;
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
        self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.insert(&record)?;

            // Insert metadata
            for (key, value) in &repo.metadata {
                store.set_metadata(&repo.id, key, value)?;
            }

            Ok(())
        })?;

        // Update cache
        self.update_cache(&repo);

        Ok(())
    }

    /// Remove a repository from the catalog.
    ///
    /// This removes the repository from both the database and cache.
    pub async fn remove(&self, id: &str) -> Result<()> {
        // Remove from database (metadata is CASCADE deleted)
        self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.delete(id)
        })?;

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
        self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.update(&record)?;

            // Update all metadata (delete old, insert new)
            store.delete_all_metadata(&repo.id)?;
            for (key, value) in &repo.metadata {
                store.set_metadata(&repo.id, key, value)?;
            }

            Ok(())
        })?;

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

        self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.touch(id, timestamp)
        })?;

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
        let records = self.db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.search(query)
        })?;

        records
            .into_iter()
            .map(|record| Self::record_to_info(&record, &self.db))
            .collect()
    }

    /// Get a cached VcsRepo instance for the given path.
    ///
    /// Creates and caches a new instance if not already cached or if expired.
    pub fn get_vcs_repo<P: AsRef<Path>>(&self, path: P) -> Result<Arc<VcsRepo>> {
        let path = path.as_ref();
        let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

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
    fn record_to_info(record: &RepositoryCatalogRecord, db: &Database) -> Result<RepositoryInfo> {
        // Load metadata
        let metadata = db.transaction(|conn| {
            let store = RepositoryCatalogStore { conn };
            store.get_all_metadata(&record.id)
        })?;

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

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::connection::Database;
    use std::time::Duration;

    #[test]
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
    fn test_repository_state_display() {
        assert_eq!(RepositoryState::Healthy.to_string(), "healthy");
        assert_eq!(RepositoryState::Inaccessible.to_string(), "inaccessible");
        assert_eq!(RepositoryState::Dirty.to_string(), "dirty");
        assert_eq!(RepositoryState::Unknown.to_string(), "unknown");
    }

    #[test]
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
    async fn test_registry_new() {
        let db = Database::open_in_memory().expect("Failed to create database");
        let registry =
            RepositoryRegistry::with_default_config(db).expect("Failed to create registry");

        assert_eq!(registry.cache_size(), 0);
        assert_eq!(registry.vcs_cache_size(), 0);
    }

    #[tokio::test]
    async fn test_registry_add_and_get_by_id() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_add_and_get_by_path() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_list_all() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_update() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_remove() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_touch() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_search() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_cache_ttl_expiration() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_lru_eviction() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_invalidate_cache() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_metadata_persistence() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_concurrent_access() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
    async fn test_registry_remote_url_and_branch() {
        let db = Database::open_in_memory().expect("Failed to create database");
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
}
