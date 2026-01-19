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

use ah_repo::VcsType;
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::SystemTime;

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
}
