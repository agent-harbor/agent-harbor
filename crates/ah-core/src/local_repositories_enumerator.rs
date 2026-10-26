// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Repository Enumerator - RepositoryRegistry-based Discovery
//!
//! This module implements repository discovery from the local `RepositoryRegistry`,
//! which provides cached, database-backed repository catalog management as part
//! of the multi-repository support feature.
//!
//! ## Integration with Multi-Repository Support
//!
//! The `LocalRepositoriesEnumerator` bridges the TUI's repository selection UI
//! with the new multi-repository infrastructure by delegating to `RepositoryRegistry`.
//! This provides:
//! - Cached repository lookups with TTL-based expiration
//! - Database persistence via SQLite
//! - Provider-based repository discovery (filesystem scanning, GitHub, GitLab)
//! - Thread-safe concurrent access

use ah_domain_types::Repository;
use async_trait::async_trait;
use std::sync::Arc;

use crate::repositories_enumerator::RepositoriesEnumerator;
use crate::repository::RepositoryRegistry;

/// Local repository enumerator using the RepositoryRegistry
///
/// Discovers repositories from the local `RepositoryRegistry` catalog, which
/// maintains a persistent, cached collection of known repositories. This
/// implementation provides:
///
/// - Fast cached lookups for frequently accessed repositories
/// - Consistent repository metadata across the application
/// - Integration with multi-provider discovery (filesystem, GitHub, GitLab)
/// - Automatic state management (healthy, dirty, inaccessible)
///
/// # Example
///
/// ```ignore
/// use ah_core::{LocalRepositoriesEnumerator, RepositoryRegistry, RepositoriesEnumerator};
/// use ah_local_db::connection::Database;
///
/// async fn example() -> anyhow::Result<()> {
///     let db = Database::open_in_memory()?;
///     let registry = Arc::new(RepositoryRegistry::with_default_config(db)?);
///     let enumerator = LocalRepositoriesEnumerator::new(registry);
///     
///     let repos = enumerator.list_repositories().await;
///     for repo in repos {
///         println!("{}: {}", repo.name, repo.url);
///     }
///     Ok(())
/// }
/// ```
pub struct LocalRepositoriesEnumerator {
    /// Repository registry for accessing the repository catalog
    registry: Arc<RepositoryRegistry>,
}

impl LocalRepositoriesEnumerator {
    /// Create a new local repository enumerator with a repository registry
    ///
    /// # Arguments
    ///
    /// * `registry` - Arc-wrapped RepositoryRegistry for thread-safe access
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_core::{LocalRepositoriesEnumerator, RepositoryRegistry};
    /// use ah_local_db::connection::Database;
    /// use std::sync::Arc;
    ///
    /// let db = Database::open_in_memory().unwrap();
    /// let registry = Arc::new(RepositoryRegistry::with_default_config(db).unwrap());
    /// let enumerator = LocalRepositoriesEnumerator::new(registry);
    /// ```
    pub fn new(registry: Arc<RepositoryRegistry>) -> Self {
        Self { registry }
    }

    /// Create a new local repository enumerator from a DatabaseManager
    ///
    /// This is a convenience method that creates a RepositoryRegistry internally
    /// from the provided DatabaseManager's database connection.
    ///
    /// # Arguments
    ///
    /// * `db_manager` - DatabaseManager providing access to the repository database
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_core::{LocalRepositoriesEnumerator, DatabaseManager};
    ///
    /// let db_manager = DatabaseManager::new().unwrap();
    /// let enumerator = LocalRepositoriesEnumerator::from_db_manager(&db_manager).unwrap();
    /// ```
    pub fn from_db_manager(db_manager: &crate::DatabaseManager) -> crate::Result<Self> {
        let registry = RepositoryRegistry::with_default_config(db_manager.database().clone())
            .map_err(|e| {
                crate::Error::generic(format!("Failed to create repository registry: {}", e))
            })?;
        Ok(Self {
            registry: Arc::new(registry),
        })
    }

    /// Get a reference to the underlying registry
    ///
    /// This allows direct access to registry features like:
    /// - `discover_all()` to trigger provider-based discovery
    /// - `search()` for fuzzy search across repositories
    /// - `refresh()` to update repository metadata
    pub fn registry(&self) -> &Arc<RepositoryRegistry> {
        &self.registry
    }
}

#[async_trait]
impl RepositoriesEnumerator for LocalRepositoriesEnumerator {
    async fn list_repositories(&self) -> Vec<Repository> {
        // Get repositories from the registry catalog
        match self.registry.list_all().await {
            Ok(mut repos) => {
                // Sort by last_accessed descending (most recently used first)
                // This ensures "recently used" repositories appear at the top of the list
                repos.sort_by(|a, b| b.last_accessed.cmp(&a.last_accessed));

                repos
                    .into_iter()
                    .map(|repo_info| {
                        // Convert RepositoryInfo to the domain Repository type
                        // Convert SystemTime to Unix timestamp for the domain type
                        let last_accessed_ts = repo_info
                            .last_accessed
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);

                        Repository {
                            id: repo_info.id,
                            name: repo_info.name,
                            path: repo_info.path.to_string_lossy().to_string(),
                            url: repo_info.remote_url.unwrap_or_default(),
                            default_branch: repo_info
                                .current_branch
                                .unwrap_or_else(|| "main".to_string()),
                            last_accessed: last_accessed_ts,
                        }
                    })
                    .collect()
            }
            Err(e) => {
                tracing::warn!("Failed to list repositories from registry: {}", e);
                Vec::new()
            }
        }
    }

    fn description(&self) -> &str {
        "Local repository registry catalog"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::connection::Database;
    use ah_repo::VcsType;

    use crate::repository::{RepositoryInfo, RepositoryRegistryConfig};

    /// Test that LocalRepositoriesEnumerator can be created and list empty catalog
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_local_enumerator_empty_catalog() {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let registry = Arc::new(
            RepositoryRegistry::new(db, RepositoryRegistryConfig::default())
                .expect("registry creation"),
        );
        let enumerator = LocalRepositoriesEnumerator::new(registry);

        let repos = enumerator.list_repositories().await;
        assert!(repos.is_empty(), "Empty catalog should return empty vec");
    }

    /// Test that LocalRepositoriesEnumerator returns correct Repository domain objects
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_local_enumerator_with_repositories() {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let registry = Arc::new(
            RepositoryRegistry::new(db, RepositoryRegistryConfig::default())
                .expect("registry creation"),
        );

        // Add a test repository to the catalog
        let repo_info = RepositoryInfo {
            id: "test-repo-1".to_string(),
            name: "Test Repository".to_string(),
            path: std::path::PathBuf::from("/tmp/test-repo"),
            remote_url: Some("https://github.com/test/repo.git".to_string()),
            current_branch: Some("main".to_string()),
            vcs_type: VcsType::Git,
            last_accessed: std::time::SystemTime::now(),
            state: crate::repository::RepositoryState::Healthy,
            metadata: std::collections::HashMap::new(),
            created_at: std::time::SystemTime::now(),
            updated_at: std::time::SystemTime::now(),
            default_branch: None,
            branches: None,
            branches_updated_at: None,
        };
        registry.add(repo_info).await.expect("add repo");

        let enumerator = LocalRepositoriesEnumerator::new(registry.clone());
        let repos = enumerator.list_repositories().await;

        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].id, "test-repo-1");
        assert_eq!(repos[0].name, "Test Repository");
        assert_eq!(repos[0].url, "https://github.com/test/repo.git");
        assert_eq!(repos[0].default_branch, "main");
    }

    /// Test description method
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_description() {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let registry = Arc::new(
            RepositoryRegistry::new(db, RepositoryRegistryConfig::default())
                .expect("registry creation"),
        );
        let enumerator = LocalRepositoriesEnumerator::new(registry);

        assert_eq!(
            enumerator.description(),
            "Local repository registry catalog"
        );
    }

    /// Test registry accessor
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_accessor() {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let registry = Arc::new(
            RepositoryRegistry::new(db, RepositoryRegistryConfig::default())
                .expect("registry creation"),
        );
        let enumerator = LocalRepositoriesEnumerator::new(registry.clone());

        // Verify we can access the registry
        assert_eq!(enumerator.registry().cache_size(), 0);
    }
}
