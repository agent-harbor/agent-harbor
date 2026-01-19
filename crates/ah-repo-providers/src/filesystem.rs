// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Filesystem-based repository discovery provider.
//!
//! Scans configured directories for version control repositories and
//! extracts metadata from the VCS system.

use ah_core::{RepositoryInfo, RepositoryProvider};
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Provider that discovers repositories by scanning the filesystem.
///
/// This provider recursively searches configured search paths for directories
/// containing version control metadata (`.git`, `.hg`, `.bzr`, `.fossil`).
///
/// # Example
///
/// ```rust,no_run
/// use ah_repo_providers::FilesystemProvider;
/// use ah_core::RepositoryProvider;
///
/// # async fn example() -> anyhow::Result<()> {
/// let provider = FilesystemProvider::new(vec![
///     "/home/user/projects".into(),
///     "/opt/repos".into(),
/// ]);
///
/// let repos = provider.list_repositories().await?;
/// println!("Found {} repositories", repos.len());
/// # Ok(())
/// # }
/// ```
pub struct FilesystemProvider {
    /// Directories to search for repositories
    search_paths: Vec<PathBuf>,
    
    /// Cache of discovered repositories (path -> RepositoryInfo)
    cache: Arc<RwLock<HashMap<PathBuf, RepositoryInfo>>>,
    
    /// Maximum depth to recurse when scanning directories
    max_depth: usize,
}

impl FilesystemProvider {
    /// Creates a new filesystem provider with the given search paths.
    ///
    /// # Arguments
    ///
    /// * `search_paths` - Directories to scan for repositories
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_repo_providers::FilesystemProvider;
    ///
    /// let provider = FilesystemProvider::new(vec![
    ///     "/home/user/projects".into()
    /// ]);
    /// ```
    pub fn new(search_paths: Vec<PathBuf>) -> Self {
        Self {
            search_paths,
            cache: Arc::new(RwLock::new(HashMap::new())),
            max_depth: 5, // Default: search up to 5 levels deep
        }
    }

    /// Sets the maximum directory depth for recursive scanning.
    ///
    /// # Arguments
    ///
    /// * `depth` - Maximum recursion depth (0 = only search root directories)
    pub fn with_max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    /// Clears the internal cache of discovered repositories.
    ///
    /// Useful when filesystem contents have changed and a fresh scan is needed.
    pub async fn clear_cache(&self) {
        self.cache.write().await.clear();
    }
}

#[async_trait]
impl RepositoryProvider for FilesystemProvider {
    /// Lists all repositories found in the configured search paths.
    ///
    /// This method performs a filesystem scan and caches results.
    /// Subsequent calls return cached data unless `refresh()` is called.
    async fn list_repositories(&self) -> Result<Vec<RepositoryInfo>> {
        // TODO: Implement actual filesystem scanning
        // For now, return empty list as placeholder
        tracing::debug!(
            "Scanning {} search paths for repositories",
            self.search_paths.len()
        );
        
        Ok(vec![])
    }

    /// Retrieves information about a specific repository by ID.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier of the repository
    async fn get_repository(&self, id: &str) -> Result<Option<RepositoryInfo>> {
        // TODO: Implement repository lookup by ID
        tracing::debug!("Looking up repository with ID: {}", id);
        let _ = id; // Suppress unused warning
        Ok(None)
    }

    /// Searches for repositories matching the given query string.
    ///
    /// Searches across repository names, paths, and remote URLs.
    ///
    /// # Arguments
    ///
    /// * `query` - Text to search for in repository metadata
    async fn search_repositories(&self, query: &str) -> Result<Vec<RepositoryInfo>> {
        // TODO: Implement search functionality
        tracing::debug!("Searching repositories for: {}", query);
        let _ = query; // Suppress unused warning
        Ok(vec![])
    }

    /// Checks if a repository is accessible.
    ///
    /// # Arguments
    ///
    /// * `repo` - Repository to check
    async fn check_access(&self, repo: &RepositoryInfo) -> Result<bool> {
        // TODO: Implement access checking
        tracing::debug!("Checking access to: {}", repo.path.display());
        
        // Basic check: does the path exist and is it a directory?
        Ok(tokio::fs::metadata(&repo.path)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false))
    }

    /// Refreshes cached metadata for a specific repository.
    ///
    /// Re-scans the repository's VCS metadata to update branch, state, etc.
    ///
    /// # Arguments
    ///
    /// * `repo` - Repository to refresh (updated in-place)
    async fn refresh(&self, repo: &mut RepositoryInfo) -> Result<()> {
        // TODO: Implement metadata refresh
        tracing::debug!("Refreshing repository: {}", repo.id);
        
        // Update the last_accessed timestamp
        repo.last_accessed = std::time::SystemTime::now();
        
        Ok(())
    }

    /// Returns the provider name.
    fn name(&self) -> &str {
        "filesystem"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::RepositoryState;
    use ah_repo::VcsType;
    use std::time::SystemTime;

    fn create_test_repo(id: &str, path: &str) -> RepositoryInfo {
        RepositoryInfo::new(
            id.to_string(),
            format!("test-repo-{}", id),
            PathBuf::from(path),
            VcsType::Git,
        )
    }

    #[tokio::test]
    async fn test_filesystem_provider_new() {
        let paths = vec![PathBuf::from("/test")];
        let provider = FilesystemProvider::new(paths.clone());
        
        assert_eq!(provider.search_paths, paths);
        assert_eq!(provider.max_depth, 5);
        assert_eq!(provider.name(), "filesystem");
    }

    #[tokio::test]
    async fn test_filesystem_provider_with_max_depth() {
        let provider = FilesystemProvider::new(vec![])
            .with_max_depth(3);
        
        assert_eq!(provider.max_depth, 3);
    }

    #[tokio::test]
    async fn test_list_repositories_empty() {
        let provider = FilesystemProvider::new(vec![]);
        let repos = provider.list_repositories().await.unwrap();
        
        assert!(repos.is_empty());
    }

    #[tokio::test]
    async fn test_get_repository_not_found() {
        let provider = FilesystemProvider::new(vec![]);
        let result = provider.get_repository("nonexistent").await.unwrap();
        
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_search_repositories_empty() {
        let provider = FilesystemProvider::new(vec![]);
        let repos = provider.search_repositories("test").await.unwrap();
        
        assert!(repos.is_empty());
    }

    #[tokio::test]
    async fn test_clear_cache() {
        let provider = FilesystemProvider::new(vec![]);
        provider.clear_cache().await;
        
        // Cache should be empty after clearing
        assert!(provider.cache.read().await.is_empty());
    }

    #[tokio::test]
    async fn test_refresh_updates_last_accessed() {
        let provider = FilesystemProvider::new(vec![]);
        let mut repo = create_test_repo("test", "/tmp/test");
        let old_accessed = repo.last_accessed;
        
        // Sleep to ensure timestamp changes
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        
        provider.refresh(&mut repo).await.unwrap();
        
        assert!(repo.last_accessed > old_accessed);
    }
}
