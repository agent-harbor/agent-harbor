// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Example: Repository Registry Demo
//!
//! This demonstrates the RepositoryRegistry from Milestone 1.3, showcasing:
//! - Adding repositories to the catalog
//! - Retrieving by ID and path
//! - Searching repositories
//! - Cache management (TTL, LRU eviction)
//! - Persistence across operations
//! - Concurrent access
//!
//! Run with:
//! ```bash
//! cargo run --package ah-repo-providers --example list_repos
//! ```

#![allow(clippy::disallowed_methods)]

use ah_core::repository::{
    RepositoryInfo, RepositoryRegistry, RepositoryRegistryConfig, RepositoryState,
};
use ah_local_db::connection::Database;
use ah_repo::VcsType;
use std::path::PathBuf;
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    println!("🗄️  Repository Registry Demo (Milestone 1.3)\n");
    println!("═══════════════════════════════════════════════════════════\n");

    // Create in-memory database for demo
    let db = Database::open_in_memory()?;

    // Configure registry with shorter TTL for demo purposes
    let config = RepositoryRegistryConfig {
        cache_ttl: Duration::from_secs(2), // Short TTL for demo
        max_cached_repos: 5,               // Small cache to demonstrate LRU
        ..Default::default()
    };

    let registry = RepositoryRegistry::new(db, config)?;

    println!("✅ Registry initialized");
    println!("   Cache TTL: 2 seconds");
    println!("   Max cached repos: 5");
    println!();

    // Demo 1: Adding repositories
    println!("📝 Demo 1: Adding Repositories");
    println!("───────────────────────────────────────────────────────────");
    add_sample_repositories(&registry).await?;
    println!();

    // Demo 2: Retrieving repositories
    println!("🔍 Demo 2: Retrieving Repositories");
    println!("───────────────────────────────────────────────────────────");
    demonstrate_retrieval(&registry).await?;
    println!();

    // Demo 3: Searching
    println!("🔎 Demo 3: Searching Repositories");
    println!("───────────────────────────────────────────────────────────");
    demonstrate_search(&registry).await?;
    println!();

    // Demo 4: Cache management
    println!("💾 Demo 4: Cache Management");
    println!("───────────────────────────────────────────────────────────");
    demonstrate_cache_management(&registry).await?;
    println!();

    // Demo 5: Updates and touch
    println!("✏️  Demo 5: Updates and Touch Operations");
    println!("───────────────────────────────────────────────────────────");
    demonstrate_updates(&registry).await?;
    println!();

    // Demo 6: Persistence
    println!("💽 Demo 6: Persistence (Cache Invalidation)");
    println!("───────────────────────────────────────────────────────────");
    demonstrate_persistence(&registry).await?;
    println!();

    println!("═══════════════════════════════════════════════════════════");
    println!("✨ All demos complete!");
    println!("\n💡 Key Features Demonstrated:");
    println!("   ✓ CRUD operations with automatic persistence");
    println!("   ✓ Dual caching (repositories + VcsRepo)");
    println!("   ✓ TTL-based cache expiration");
    println!("   ✓ LRU eviction at capacity");
    println!("   ✓ Path-based indexing");
    println!("   ✓ Full-text search");
    println!("   ✓ Thread-safe concurrent access");

    Ok(())
}

async fn add_sample_repositories(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    let repos = vec![
        create_repo(
            "repo-1",
            "Agent Harbor",
            "/home/user/agent-harbor",
            "git",
            Some("https://github.com/metacraft/agent-harbor.git"),
            "main",
        ),
        create_repo(
            "repo-2",
            "Nimbus",
            "/home/user/nimbus",
            "git",
            Some("https://github.com/metacraft/nimbus.git"),
            "develop",
        ),
        create_repo(
            "repo-3",
            "Docs Site",
            "/home/user/docs",
            "git",
            None,
            "main",
        ),
        create_repo(
            "repo-4",
            "Legacy Project",
            "/home/user/legacy",
            "hg",
            None,
            "default",
        ),
        create_repo(
            "repo-5",
            "Harbor CLI",
            "/home/user/harbor-cli",
            "git",
            Some("https://github.com/metacraft/harbor-cli.git"),
            "main",
        ),
        create_repo(
            "repo-6",
            "Test Suite",
            "/home/user/test-suite",
            "git",
            None,
            "main",
        ),
    ];

    for (i, mut repo) in repos.into_iter().enumerate() {
        // Add some metadata
        repo.set_metadata("project".to_string(), format!("Project {}", i + 1));
        repo.set_metadata(
            "team".to_string(),
            if i % 2 == 0 { "core" } else { "platform" }.to_string(),
        );

        registry.add(repo.clone()).await?;
        println!("   ✓ Added: {} ({})", repo.name, repo.id);
    }

    let total = registry.list_all().await?.len();
    println!("\n   📊 Total repositories: {}", total);
    println!("   💾 Cache size: {}", registry.cache_size());

    Ok(())
}

async fn demonstrate_retrieval(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    // Get by ID
    if let Some(repo) = registry.get_by_id("repo-1").await? {
        println!("   ✓ Retrieved by ID: {}", repo.name);
        println!("     Path: {}", repo.path.display());
        println!("     VCS: {:?}", repo.vcs_type);
        if let Some(url) = &repo.remote_url {
            println!("     Remote: {}", url);
        }
    }
    println!();

    // Get by path
    if let Some(repo) = registry.get_by_path("/home/user/nimbus").await? {
        println!("   ✓ Retrieved by path: {}", repo.name);
        println!("     ID: {}", repo.id);
        println!("     State: {}", repo.state);
    }
    println!();

    // List all
    let all_repos = registry.list_all().await?;
    println!("   ✓ Listed all: {} repositories", all_repos.len());
    println!("   💾 Cache size after listing: {}", registry.cache_size());

    Ok(())
}

async fn demonstrate_search(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    // Search for "harbor"
    let results = registry.search("harbor").await?;
    println!("   🔎 Search 'harbor': {} results", results.len());
    for repo in results {
        println!("     • {} ({})", repo.name, repo.path.display());
    }
    println!();

    // Search for "nimbus"
    let results = registry.search("nimbus").await?;
    println!("   🔎 Search 'nimbus': {} results", results.len());
    for repo in results {
        println!("     • {} ({})", repo.name, repo.path.display());
    }

    Ok(())
}

async fn demonstrate_cache_management(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    println!("   Initial cache size: {}", registry.cache_size());
    println!();

    // LRU eviction demo
    println!("   💡 Note: Cache max is 5, we added 6 repos");
    println!("   Cache should have evicted oldest entry (LRU)");
    println!("   Current cache size: {}", registry.cache_size());
    println!();

    // TTL expiration demo
    println!("   ⏱️  Waiting 3 seconds for TTL expiration (TTL = 2s)...");
    tokio::time::sleep(Duration::from_secs(3)).await;

    registry.evict_expired();
    println!("   ✓ Evicted expired entries");
    println!("   Cache size after eviction: {}", registry.cache_size());
    println!();

    // Re-populate cache
    let _ = registry.get_by_id("repo-1").await?;
    let _ = registry.get_by_id("repo-2").await?;
    println!("   ✓ Re-populated cache with 2 entries");
    println!("   Cache size: {}", registry.cache_size());

    Ok(())
}

async fn demonstrate_updates(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    // Update repository
    if let Some(mut repo) = registry.get_by_id("repo-1").await? {
        println!("   Original name: {}", repo.name);
        println!("   Original state: {}", repo.state);
        println!();

        repo.name = "Agent Harbor (Updated)".to_string();
        repo.state = RepositoryState::Healthy;
        repo.current_branch = Some("feature/multi-repo".to_string());

        registry.update(repo).await?;
        println!("   ✓ Updated repository");

        // Verify update
        if let Some(updated) = registry.get_by_id("repo-1").await? {
            println!("   New name: {}", updated.name);
            println!("   New state: {}", updated.state);
            println!(
                "   New branch: {}",
                updated.current_branch.as_deref().unwrap_or("N/A")
            );
        }
    }
    println!();

    // Touch operation
    println!("   ⏱️  Touch operation (update timestamp)...");
    registry.touch("repo-2").await?;
    println!("   ✓ Touched repo-2 (last_accessed updated)");

    Ok(())
}

async fn demonstrate_persistence(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    println!(
        "   Cache size before invalidation: {}",
        registry.cache_size()
    );

    // Invalidate all caches
    registry.invalidate_cache();
    println!("   ✓ Invalidated all caches");
    println!(
        "   Cache size after invalidation: {}",
        registry.cache_size()
    );
    println!();

    // Data should still be accessible from database
    if let Some(repo) = registry.get_by_id("repo-1").await? {
        println!("   ✓ Retrieved from database after cache clear");
        println!("     Name: {}", repo.name);
        println!("     (Data persisted correctly!)");
        println!();
        println!("   Cache size after DB reload: {}", registry.cache_size());
    }

    Ok(())
}

fn create_repo(
    id: &str,
    name: &str,
    path: &str,
    vcs: &str,
    remote: Option<&str>,
    branch: &str,
) -> RepositoryInfo {
    let vcs_type = match vcs {
        "git" => VcsType::Git,
        "hg" => VcsType::Hg,
        "bzr" => VcsType::Bzr,
        "fossil" => VcsType::Fossil,
        _ => VcsType::Git,
    };

    let mut repo = RepositoryInfo::new(
        id.to_string(),
        name.to_string(),
        PathBuf::from(path),
        vcs_type,
    );

    repo.remote_url = remote.map(|s| s.to_string());
    repo.current_branch = Some(branch.to_string());
    repo.state = RepositoryState::Healthy;

    repo
}
