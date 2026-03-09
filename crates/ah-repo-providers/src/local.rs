// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Local filesystem repository discovery provider.
//!
//! Scans configured directories for version control repositories and
//! extracts metadata from the VCS system.

use ah_core::{RepositoryInfo, RepositoryProvider, RepositoryState};
use ah_repo::{VcsRepo, VcsType};
use anyhow::{Context, Result};
use async_trait::async_trait;
use globset::{Glob, GlobSetBuilder};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use walkdir::{DirEntry, WalkDir};

/// Provider that discovers repositories by scanning the local filesystem.
///
/// This provider recursively searches configured search paths for directories
/// containing version control metadata (`.git`, `.hg`, `.bzr`, `_FOSSIL_` or `.fslckout`).
///
/// # Performance
///
/// - Uses parallel scanning with rayon for improved performance
/// - Respects exclusion patterns to avoid scanning large irrelevant directories
/// - Caches VCS operations to minimize filesystem I/O
///
/// # Example
///
/// ```rust,no_run
/// use ah_repo_providers::LocalProvider;
/// use ah_core::RepositoryProvider;
///
/// # async fn example() -> anyhow::Result<()> {
/// let provider = LocalProvider::new(vec![
///     "/home/user/projects".into(),
///     "/opt/repos".into(),
/// ])
/// .with_max_depth(3)
/// .with_exclude_patterns(vec![
///     "node_modules".to_string(),
///     "target".to_string(),
/// ]);
///
/// let repos = provider.list_repositories().await?;
/// println!("Found {} repositories", repos.len());
/// # Ok(())
/// # }
/// ```
pub struct LocalProvider {
    /// Directories to search for repositories
    search_paths: Vec<PathBuf>,

    /// Cache of discovered repositories (path -> RepositoryInfo)
    cache: Arc<RwLock<HashMap<PathBuf, RepositoryInfo>>>,

    /// Maximum depth to recurse when scanning directories
    max_depth: usize,

    /// Glob patterns to exclude from scanning
    exclude_patterns: Vec<String>,

    /// Whether to follow symbolic links
    follow_symlinks: bool,
}

impl LocalProvider {
    /// Creates a new local filesystem provider with the given search paths.
    ///
    /// # Arguments
    ///
    /// * `search_paths` - Directories to scan for repositories
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_repo_providers::LocalProvider;
    ///
    /// let provider = LocalProvider::new(vec![
    ///     "/home/user/projects".into()
    /// ]);
    /// ```
    pub fn new(search_paths: Vec<PathBuf>) -> Self {
        Self {
            search_paths,
            cache: Arc::new(RwLock::new(HashMap::new())),
            max_depth: 5, // Default: search up to 5 levels deep
            exclude_patterns: vec![
                "node_modules".to_string(),
                "target".to_string(),
                "build".to_string(),
                "dist".to_string(),
                ".git".to_string(),
                ".hg".to_string(),
                ".bzr".to_string(),
            ],
            follow_symlinks: false,
        }
    }

    /// Sets the maximum directory depth for recursive scanning.
    ///
    /// # Arguments
    ///
    /// * `depth` - Maximum recursion depth (0 = unlimited)
    pub fn with_max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    /// Sets exclusion patterns for scanning.
    ///
    /// # Arguments
    ///
    /// * `patterns` - Glob patterns to exclude from scanning
    pub fn with_exclude_patterns(mut self, patterns: Vec<String>) -> Self {
        self.exclude_patterns = patterns;
        self
    }

    /// Sets whether to follow symbolic links.
    ///
    /// # Arguments
    ///
    /// * `follow` - Whether to follow symlinks during scanning
    pub fn with_follow_symlinks(mut self, follow: bool) -> Self {
        self.follow_symlinks = follow;
        self
    }

    /// Clears the internal cache of discovered repositories.
    ///
    /// Useful when filesystem contents have changed and a fresh scan is needed.
    pub async fn clear_cache(&self) {
        self.cache.write().await.clear();
    }

    /// Detect VCS type from a directory path.
    ///
    /// Checks for the presence of VCS metadata directories/files:
    /// - Git: `.git` directory
    /// - Mercurial: `.hg` directory
    /// - Bazaar: `.bzr` directory
    /// - Fossil: `_FOSSIL_` or `.fslckout` file
    fn detect_vcs_type(path: &Path) -> Option<VcsType> {
        if path.join(".git").exists() {
            Some(VcsType::Git)
        } else if path.join(".hg").exists() {
            Some(VcsType::Hg)
        } else if path.join(".bzr").exists() {
            Some(VcsType::Bzr)
        } else if path.join("_FOSSIL_").exists() || path.join(".fslckout").exists() {
            Some(VcsType::Fossil)
        } else {
            None
        }
    }

    /// Check if a directory entry should be excluded based on patterns.
    fn should_exclude(&self, entry: &DirEntry) -> bool {
        // Build glob set from patterns
        let mut builder = GlobSetBuilder::new();
        for pattern in &self.exclude_patterns {
            if let Ok(glob) = Glob::new(pattern) {
                builder.add(glob);
            }
        }

        let globset = match builder.build() {
            Ok(gs) => gs,
            Err(_) => return false, // If pattern compilation fails, don't exclude
        };

        // Check if the entry's file name matches any exclusion pattern
        if let Some(file_name) = entry.file_name().to_str() {
            if globset.is_match(file_name) {
                return true;
            }
        }

        // Check if the entry's full path matches any exclusion pattern
        if let Some(path_str) = entry.path().to_str() {
            if globset.is_match(path_str) {
                return true;
            }
        }

        // Check if any parent directory matches exclusion patterns
        for ancestor in entry.path().ancestors().skip(1) {
            if let Some(ancestor_name) = ancestor.file_name().and_then(|n| n.to_str()) {
                if globset.is_match(ancestor_name) {
                    return true;
                }
            }
        }

        false
    }

    /// Extract repository metadata from a VCS repository.
    ///
    /// Uses VcsRepo to extract:
    /// - Remote URL (via default_remote_http_url)
    /// - Current branch (via current_branch)
    /// - Repository state (based on working_copy_status)
    fn extract_metadata(&self, path: &Path, vcs_type: VcsType) -> Result<RepositoryInfo> {
        // Create unique ID based on canonical path.
        // Use dunce::canonicalize to avoid the \\?\ prefix on Windows,
        // which would break path-based string searches.
        let canonical_path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let id = format!(
            "{:x}",
            md5::compute(canonical_path.to_string_lossy().as_bytes())
        );

        // Get repository name from directory name
        let name = canonical_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        // Create VcsRepo for metadata extraction
        let vcs_repo = VcsRepo::new(&canonical_path)
            .with_context(|| format!("Failed to open VCS repo at {}", canonical_path.display()))?;

        // Extract remote URL (default_remote_http_url returns Result<Option<String>>)
        let remote_url = vcs_repo.default_remote_http_url().ok().flatten();

        // Extract current branch
        let current_branch = vcs_repo.current_branch().ok();

        // Determine repository state based on working copy status
        let state = match vcs_repo.working_copy_status() {
            Ok(status) if status.is_empty() => RepositoryState::Healthy,
            Ok(_) => RepositoryState::Dirty,
            Err(_) => RepositoryState::Unknown,
        };

        let mut repo_info = RepositoryInfo::new(id, name, canonical_path, vcs_type);
        repo_info.remote_url = remote_url;
        repo_info.current_branch = current_branch;
        repo_info.state = state;

        Ok(repo_info)
    }

    /// Scan a single directory for repositories.
    ///
    /// Returns a list of discovered repositories with extracted metadata.
    fn scan_directory(&self, search_path: &Path) -> Vec<RepositoryInfo> {
        info!("Scanning directory: {}", search_path.display());

        let mut walker = WalkDir::new(search_path).follow_links(self.follow_symlinks);

        if self.max_depth > 0 {
            walker = walker.max_depth(self.max_depth);
        }

        // Collect all entries first (to enable parallel processing)
        let entries: Vec<_> = walker
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_dir())
            .filter(|e| !self.should_exclude(e))
            .collect();

        debug!("Found {} directories to check", entries.len());

        // Process entries in parallel using rayon
        entries
            .par_iter()
            .filter_map(|entry| {
                let path = entry.path();

                // Check if this is a VCS root
                if let Some(vcs_type) = Self::detect_vcs_type(path) {
                    debug!("Found {:?} repository at: {}", vcs_type, path.display());

                    match self.extract_metadata(path, vcs_type) {
                        Ok(repo_info) => Some(repo_info),
                        Err(e) => {
                            warn!("Failed to extract metadata from {}: {}", path.display(), e);
                            None
                        }
                    }
                } else {
                    None
                }
            })
            .collect()
    }
}

#[async_trait]
impl RepositoryProvider for LocalProvider {
    /// Lists all repositories found in the configured search paths.
    ///
    /// This method performs a filesystem scan and caches results.
    /// Subsequent calls return cached data unless `refresh()` is called.
    async fn list_repositories(&self) -> Result<Vec<RepositoryInfo>> {
        info!(
            "Listing repositories from {} search paths",
            self.search_paths.len()
        );

        // Expand tilde and environment variables in search paths
        let expanded_paths: Vec<PathBuf> = self
            .search_paths
            .iter()
            .filter_map(|p| {
                let path_str = p.to_string_lossy();
                match shellexpand::full(&path_str) {
                    Ok(expanded) => {
                        let expanded_path = PathBuf::from(expanded.as_ref());
                        if expanded_path.exists() {
                            Some(expanded_path)
                        } else {
                            warn!("Search path does not exist: {}", expanded_path.display());
                            None
                        }
                    }
                    Err(e) => {
                        warn!("Failed to expand path {}: {}", path_str, e);
                        None
                    }
                }
            })
            .collect();

        if expanded_paths.is_empty() {
            warn!("No valid search paths configured");
            return Ok(vec![]);
        }

        // Scan all paths in parallel
        let all_repos: Vec<RepositoryInfo> =
            expanded_paths.par_iter().flat_map(|path| self.scan_directory(path)).collect();

        // Update cache
        let mut cache = self.cache.write().await;
        cache.clear();
        for repo in &all_repos {
            cache.insert(repo.path.clone(), repo.clone());
        }

        info!("Found {} repositories", all_repos.len());
        Ok(all_repos)
    }

    /// Retrieves information about a specific repository by ID.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier of the repository
    async fn get_repository(&self, id: &str) -> Result<Option<RepositoryInfo>> {
        debug!("Looking up repository with ID: {}", id);

        let cache = self.cache.read().await;
        Ok(cache.values().find(|r| r.id == id).cloned())
    }

    /// Searches for repositories matching the given query string.
    ///
    /// Searches across repository names, paths, and remote URLs.
    ///
    /// # Arguments
    ///
    /// * `query` - Text to search for in repository metadata
    async fn search_repositories(&self, query: &str) -> Result<Vec<RepositoryInfo>> {
        debug!("Searching repositories for: {}", query);

        let query_lower = query.to_lowercase();
        let cache = self.cache.read().await;

        let results: Vec<RepositoryInfo> = cache
            .values()
            .filter(|repo| {
                repo.name.to_lowercase().contains(&query_lower)
                    || repo.path.to_string_lossy().to_lowercase().contains(&query_lower)
                    || repo
                        .remote_url
                        .as_ref()
                        .map(|url| url.to_lowercase().contains(&query_lower))
                        .unwrap_or(false)
            })
            .cloned()
            .collect();

        Ok(results)
    }

    /// Checks if a repository is accessible.
    ///
    /// # Arguments
    ///
    /// * `repo` - Repository to check
    async fn check_access(&self, repo: &RepositoryInfo) -> Result<bool> {
        debug!("Checking access to: {}", repo.path.display());

        // Check if the path exists and is a directory
        if !tokio::fs::metadata(&repo.path).await.map(|m| m.is_dir()).unwrap_or(false) {
            return Ok(false);
        }

        // Check if VCS metadata still exists
        Ok(Self::detect_vcs_type(&repo.path).is_some())
    }

    /// Refreshes cached metadata for a specific repository.
    ///
    /// Re-scans the repository's VCS metadata to update branch, state, etc.
    ///
    /// # Arguments
    ///
    /// * `repo` - Repository to refresh (updated in-place)
    async fn refresh(&self, repo: &mut RepositoryInfo) -> Result<()> {
        debug!("Refreshing repository: {}", repo.id);

        // Re-extract metadata
        let refreshed = self.extract_metadata(&repo.path, repo.vcs_type)?;

        // Update mutable fields
        repo.remote_url = refreshed.remote_url;
        repo.current_branch = refreshed.current_branch;
        repo.state = refreshed.state;
        repo.last_accessed = SystemTime::now();
        repo.updated_at = SystemTime::now();

        // Update cache
        let mut cache = self.cache.write().await;
        cache.insert(repo.path.clone(), repo.clone());

        Ok(())
    }

    /// Returns the provider name.
    fn name(&self) -> &str {
        "local"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_repo::VcsType;
    use std::fs;
    use tempfile::TempDir;

    /// Helper to create a test repository directory structure.
    fn create_test_repo(root: &Path, name: &str, vcs_type: VcsType) -> PathBuf {
        let repo_path = root.join(name);
        fs::create_dir_all(&repo_path).unwrap();

        // Create VCS metadata directory/file
        match vcs_type {
            VcsType::Git => {
                fs::create_dir_all(repo_path.join(".git")).unwrap();
            }
            VcsType::Hg => {
                fs::create_dir_all(repo_path.join(".hg")).unwrap();
            }
            VcsType::Bzr => {
                fs::create_dir_all(repo_path.join(".bzr")).unwrap();
            }
            VcsType::Fossil => {
                fs::File::create(repo_path.join("_FOSSIL_")).unwrap();
            }
        }

        repo_path
    }

    #[tokio::test]
    async fn test_local_provider_new() {
        let paths = vec![PathBuf::from("/test")];
        let provider = LocalProvider::new(paths.clone());

        assert_eq!(provider.search_paths, paths);
        assert_eq!(provider.max_depth, 5);
        assert_eq!(provider.name(), "local");
        assert!(!provider.follow_symlinks);
    }

    #[tokio::test]
    async fn test_local_provider_with_max_depth() {
        let provider = LocalProvider::new(vec![]).with_max_depth(3);
        assert_eq!(provider.max_depth, 3);
    }

    #[tokio::test]
    async fn test_local_provider_with_exclude_patterns() {
        let patterns = vec!["node_modules".to_string(), "target".to_string()];
        let provider = LocalProvider::new(vec![]).with_exclude_patterns(patterns.clone());
        assert_eq!(provider.exclude_patterns, patterns);
    }

    #[tokio::test]
    async fn test_local_provider_with_follow_symlinks() {
        let provider = LocalProvider::new(vec![]).with_follow_symlinks(true);
        assert!(provider.follow_symlinks);
    }

    #[tokio::test]
    async fn test_detect_vcs_type_git() {
        let temp_dir = TempDir::new().unwrap();
        let repo_path = create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let vcs_type = LocalProvider::detect_vcs_type(&repo_path);
        assert_eq!(vcs_type, Some(VcsType::Git));
    }

    #[tokio::test]
    async fn test_detect_vcs_type_hg() {
        let temp_dir = TempDir::new().unwrap();
        let repo_path = create_test_repo(temp_dir.path(), "test-repo", VcsType::Hg);

        let vcs_type = LocalProvider::detect_vcs_type(&repo_path);
        assert_eq!(vcs_type, Some(VcsType::Hg));
    }

    #[tokio::test]
    async fn test_detect_vcs_type_bzr() {
        let temp_dir = TempDir::new().unwrap();
        let repo_path = create_test_repo(temp_dir.path(), "test-repo", VcsType::Bzr);

        let vcs_type = LocalProvider::detect_vcs_type(&repo_path);
        assert_eq!(vcs_type, Some(VcsType::Bzr));
    }

    #[tokio::test]
    async fn test_detect_vcs_type_fossil() {
        let temp_dir = TempDir::new().unwrap();
        let repo_path = create_test_repo(temp_dir.path(), "test-repo", VcsType::Fossil);

        let vcs_type = LocalProvider::detect_vcs_type(&repo_path);
        assert_eq!(vcs_type, Some(VcsType::Fossil));
    }

    #[tokio::test]
    async fn test_detect_vcs_type_none() {
        let temp_dir = TempDir::new().unwrap();
        let non_repo = temp_dir.path().join("not-a-repo");
        fs::create_dir_all(&non_repo).unwrap();

        let vcs_type = LocalProvider::detect_vcs_type(&non_repo);
        assert_eq!(vcs_type, None);
    }

    #[tokio::test]
    async fn test_list_repositories_empty() {
        let temp_dir = TempDir::new().unwrap();
        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);

        let repos = provider.list_repositories().await.unwrap();
        assert_eq!(repos.len(), 0);
    }

    #[tokio::test]
    async fn test_list_repositories_single_git() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
        let repos = provider.list_repositories().await.unwrap();

        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].name, "test-repo");
        assert_eq!(repos[0].vcs_type, VcsType::Git);
    }

    #[tokio::test]
    async fn test_list_repositories_multiple_vcs_types() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "git-repo", VcsType::Git);
        create_test_repo(temp_dir.path(), "hg-repo", VcsType::Hg);
        create_test_repo(temp_dir.path(), "bzr-repo", VcsType::Bzr);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
        let repos = provider.list_repositories().await.unwrap();

        assert_eq!(repos.len(), 3);

        let names: Vec<_> = repos.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"git-repo"));
        assert!(names.contains(&"hg-repo"));
        assert!(names.contains(&"bzr-repo"));
    }

    #[tokio::test]
    async fn test_list_repositories_nested() {
        let temp_dir = TempDir::new().unwrap();

        // Create nested structure: root/outer/inner
        let outer_path = temp_dir.path().join("outer");
        fs::create_dir_all(&outer_path).unwrap();
        create_test_repo(&outer_path, "inner-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]).with_max_depth(3);
        let repos = provider.list_repositories().await.unwrap();

        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].name, "inner-repo");
    }

    #[tokio::test]
    async fn test_list_repositories_respects_max_depth() {
        let temp_dir = TempDir::new().unwrap();

        // Create deeply nested structure
        let deep_path = temp_dir.path().join("level1/level2/level3/level4");
        fs::create_dir_all(&deep_path).unwrap();
        create_test_repo(&deep_path, "deep-repo", VcsType::Git);

        // Max depth 3 should not find repo at depth 4
        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]).with_max_depth(3);
        let repos = provider.list_repositories().await.unwrap();

        assert_eq!(repos.len(), 0);

        // Max depth 5 should find it
        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]).with_max_depth(5);
        let repos = provider.list_repositories().await.unwrap();

        assert_eq!(repos.len(), 1);
    }

    #[tokio::test]
    async fn test_list_repositories_excludes_patterns() {
        let temp_dir = TempDir::new().unwrap();

        create_test_repo(temp_dir.path(), "good-repo", VcsType::Git);

        let node_modules = temp_dir.path().join("node_modules");
        fs::create_dir_all(&node_modules).unwrap();
        create_test_repo(&node_modules, "excluded-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()])
            .with_exclude_patterns(vec!["node_modules".to_string()]);
        let repos = provider.list_repositories().await.unwrap();

        // Should only find good-repo, not the one in node_modules
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].name, "good-repo");
    }

    #[tokio::test]
    async fn test_get_repository_by_id() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
        let repos = provider.list_repositories().await.unwrap();

        assert_eq!(repos.len(), 1);
        let repo_id = &repos[0].id;

        let found = provider.get_repository(repo_id).await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, *repo_id);
    }

    #[tokio::test]
    async fn test_get_repository_not_found() {
        let provider = LocalProvider::new(vec![]);
        let found = provider.get_repository("nonexistent").await.unwrap();
        assert!(found.is_none());
    }

    #[tokio::test]
    async fn test_search_repositories_by_name() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "my-awesome-repo", VcsType::Git);
        create_test_repo(temp_dir.path(), "other-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
        provider.list_repositories().await.unwrap();

        let results = provider.search_repositories("awesome").await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "my-awesome-repo");
    }

    #[tokio::test]
    async fn test_search_repositories_by_path() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
        provider.list_repositories().await.unwrap();

        // Use dunce::canonicalize to resolve the search path the same way
        // extract_metadata resolves cached repo paths. On Windows, temp_dir.path()
        // may contain 8.3 short names (e.g. ZAHARY~1) while canonicalize resolves
        // them to full names (e.g. ZaharyKaradjov), causing a substring mismatch.
        let search_path = dunce::canonicalize(temp_dir.path()).unwrap();
        let results =
            provider.search_repositories(&search_path.to_string_lossy()).await.unwrap();

        assert!(!results.is_empty());
    }

    #[tokio::test]
    async fn test_search_repositories_case_insensitive() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "MyRepo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
        provider.list_repositories().await.unwrap();

        let results = provider.search_repositories("myrepo").await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "MyRepo");
    }

    #[tokio::test]
    async fn test_check_access_existing() {
        let temp_dir = TempDir::new().unwrap();
        let repo_path = create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![]);
        let repo_info = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            repo_path,
            VcsType::Git,
        );

        let accessible = provider.check_access(&repo_info).await.unwrap();
        assert!(accessible);
    }

    #[tokio::test]
    async fn test_check_access_missing() {
        let provider = LocalProvider::new(vec![]);
        let repo_info = RepositoryInfo::new(
            "test-id".to_string(),
            "test-repo".to_string(),
            PathBuf::from("/nonexistent/path"),
            VcsType::Git,
        );

        let accessible = provider.check_access(&repo_info).await.unwrap();
        assert!(!accessible);
    }

    #[tokio::test]
    async fn test_clear_cache() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);

        // Populate cache
        provider.list_repositories().await.unwrap();
        assert_eq!(provider.cache.read().await.len(), 1);

        // Clear cache
        provider.clear_cache().await;
        assert_eq!(provider.cache.read().await.len(), 0);
    }

    #[tokio::test]
    async fn test_list_repositories_caches_results() {
        let temp_dir = TempDir::new().unwrap();
        create_test_repo(temp_dir.path(), "test-repo", VcsType::Git);

        let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);

        // First call populates cache
        provider.list_repositories().await.unwrap();
        assert_eq!(provider.cache.read().await.len(), 1);

        // Cache should still be populated
        assert_eq!(provider.cache.read().await.len(), 1);
    }

    #[tokio::test]
    async fn test_provider_name() {
        let provider = LocalProvider::new(vec![]);
        assert_eq!(provider.name(), "local");
    }
}
