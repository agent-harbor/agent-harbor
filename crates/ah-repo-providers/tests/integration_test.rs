// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Integration tests for LocalProvider with RepositoryRegistry.
//!
//! These tests verify the complete workflow of repository discovery,
//! cataloging, and management.

use ah_core::repository::RepositoryRegistry;
use ah_local_db::connection::Database;
use ah_repo::VcsType;
use ah_repo_providers::LocalProvider;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

/// Helper to create a test repository directory structure.
fn create_test_repo(root: &std::path::Path, name: &str, vcs_type: VcsType) -> PathBuf {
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
async fn test_full_discovery_workflow() {
    // Setup: Create temp directory with multiple repositories
    let temp_dir = TempDir::new().unwrap();
    create_test_repo(temp_dir.path(), "repo1", VcsType::Git);
    create_test_repo(temp_dir.path(), "repo2", VcsType::Hg);
    create_test_repo(temp_dir.path(), "repo3", VcsType::Bzr);

    // Create in-memory database
    let db = Database::open_in_memory().await.unwrap();

    // Initialize registry
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    // Register LocalProvider
    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    // Discover repositories
    let discovered_count = registry.discover_all().await.unwrap();
    assert_eq!(discovered_count, 3);

    // Verify repositories are in catalog
    let all_repos = registry.list_all().await.unwrap();
    assert_eq!(all_repos.len(), 3);

    let names: Vec<_> = all_repos.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"repo1"));
    assert!(names.contains(&"repo2"));
    assert!(names.contains(&"repo3"));
}

#[tokio::test]
async fn test_discovery_no_duplicates() {
    // Setup: Create one repository
    let temp_dir = TempDir::new().unwrap();
    create_test_repo(temp_dir.path(), "repo1", VcsType::Git);

    // Create in-memory database
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    // Register provider
    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    // First discovery
    let first_count = registry.discover_all().await.unwrap();
    assert_eq!(first_count, 1);

    // Second discovery (should find no new repositories)
    let second_count = registry.discover_all().await.unwrap();
    assert_eq!(second_count, 0);

    // Verify only one repository in catalog
    let all_repos = registry.list_all().await.unwrap();
    assert_eq!(all_repos.len(), 1);
}

#[tokio::test]
async fn test_discovery_from_specific_provider() {
    // Setup
    let temp_dir = TempDir::new().unwrap();
    create_test_repo(temp_dir.path(), "repo1", VcsType::Git);

    // Create registry
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    // Register provider
    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    // Discover from specific provider
    let discovered_count = registry.discover_from("local").await.unwrap();
    assert_eq!(discovered_count, 1);

    // Verify repository in catalog
    let all_repos = registry.list_all().await.unwrap();
    assert_eq!(all_repos.len(), 1);
    assert_eq!(all_repos[0].name, "repo1");
}

#[tokio::test]
async fn test_discovery_with_exclusion_patterns() {
    // Setup: Create repos in different directories
    let temp_dir = TempDir::new().unwrap();
    create_test_repo(temp_dir.path(), "good-repo", VcsType::Git);

    let excluded_dir = temp_dir.path().join("node_modules");
    fs::create_dir_all(&excluded_dir).unwrap();
    create_test_repo(&excluded_dir, "bad-repo", VcsType::Git);

    // Create registry
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    // Register provider with exclusion pattern
    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()])
        .with_exclude_patterns(vec!["node_modules".to_string()]);
    registry.register_provider(Arc::new(provider));

    // Discover
    let discovered_count = registry.discover_all().await.unwrap();
    assert_eq!(discovered_count, 1);

    // Verify only good-repo found
    let all_repos = registry.list_all().await.unwrap();
    assert_eq!(all_repos.len(), 1);
    assert_eq!(all_repos[0].name, "good-repo");
}

#[tokio::test]
async fn test_refresh_after_discovery() {
    // Setup
    let temp_dir = TempDir::new().unwrap();
    create_test_repo(temp_dir.path(), "repo1", VcsType::Git);

    // Create registry and discover
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    registry.discover_all().await.unwrap();

    // Get repository
    let repos = registry.list_all().await.unwrap();
    let repo_id = &repos[0].id;

    // Refresh should succeed
    assert!(registry.refresh(repo_id).await.is_ok());

    // Verify repository still accessible
    let repo = registry.get_by_id(repo_id).await.unwrap();
    assert!(repo.is_some());
}

#[tokio::test]
async fn test_get_by_path_after_discovery() {
    // Setup
    let temp_dir = TempDir::new().unwrap();
    let repo_path = create_test_repo(temp_dir.path(), "repo1", VcsType::Git);

    // Create registry and discover
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    registry.discover_all().await.unwrap();

    // Get repository by path
    let repo = registry.get_by_path(&repo_path).await.unwrap();
    assert!(repo.is_some());
    assert_eq!(repo.unwrap().name, "repo1");
}

#[tokio::test]
async fn test_search_discovered_repositories() {
    // Setup
    let temp_dir = TempDir::new().unwrap();
    create_test_repo(temp_dir.path(), "my-awesome-project", VcsType::Git);
    create_test_repo(temp_dir.path(), "other-project", VcsType::Git);

    // Create registry and discover
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    registry.discover_all().await.unwrap();

    // Search
    let results = registry.search("awesome").await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, "my-awesome-project");
}

#[tokio::test]
async fn test_multiple_providers() {
    // Setup: Two separate directories
    let temp_dir1 = TempDir::new().unwrap();
    let temp_dir2 = TempDir::new().unwrap();

    create_test_repo(temp_dir1.path(), "repo-from-dir1", VcsType::Git);
    create_test_repo(temp_dir2.path(), "repo-from-dir2", VcsType::Hg);

    // Create registry
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    // Register two providers
    let provider1 = LocalProvider::new(vec![temp_dir1.path().to_path_buf()]);
    let provider2 = LocalProvider::new(vec![temp_dir2.path().to_path_buf()]);

    registry.register_provider(Arc::new(provider1));
    registry.register_provider(Arc::new(provider2));

    // Discover from all providers
    let discovered_count = registry.discover_all().await.unwrap();
    assert_eq!(discovered_count, 2);

    // Verify both repos found
    let all_repos = registry.list_all().await.unwrap();
    assert_eq!(all_repos.len(), 2);

    let names: Vec<_> = all_repos.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"repo-from-dir1"));
    assert!(names.contains(&"repo-from-dir2"));
}

#[tokio::test]
async fn test_empty_discovery() {
    // Setup: Empty directory
    let temp_dir = TempDir::new().unwrap();

    // Create registry
    let db = Database::open_in_memory().await.unwrap();
    let registry = RepositoryRegistry::with_default_config(db).unwrap();

    // Register provider
    let provider = LocalProvider::new(vec![temp_dir.path().to_path_buf()]);
    registry.register_provider(Arc::new(provider));

    // Discover (should find nothing)
    let discovered_count = registry.discover_all().await.unwrap();
    assert_eq!(discovered_count, 0);

    // Verify catalog is empty
    let all_repos = registry.list_all().await.unwrap();
    assert_eq!(all_repos.len(), 0);
}
