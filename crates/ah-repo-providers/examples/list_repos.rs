// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Example: Repository Discovery with LocalProvider
//!
//! This demonstrates the LocalProvider from Milestone 2.1 and 2.2, showcasing:
//! - Automatic discovery of VCS repositories from local filesystem
//! - Integration with RepositoryRegistry
//! - Parallel scanning with rayon
//! - VCS detection (Git, Mercurial, Bazaar, Fossil)
//! - Metadata extraction (remote URL, branch, state)
//! - Exclusion patterns (node_modules, target, etc.)
//! - Search and retrieval of discovered repositories
//!
//! Run with:
//! ```bash
//! cargo run --package ah-repo-providers --example list_repos
//! ```

#![allow(clippy::disallowed_methods)]

use ah_core::repository::{RepositoryRegistry, RepositoryRegistryConfig};
use ah_local_db::connection::Database;
use ah_repo_providers::LocalProvider;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Enable logging for better visibility
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();

    println!("🔍 LocalProvider Discovery Demo (Milestones 2.1 & 2.2)\n");
    println!("═══════════════════════════════════════════════════════════\n");

    // Create in-memory database for demo
    let db = Database::open_in_memory().await?;

    // Configure registry
    let config = RepositoryRegistryConfig {
        cache_ttl: Duration::from_secs(300),
        max_cached_repos: 100,
        ..Default::default()
    };

    let registry = RepositoryRegistry::new(db, config)?;
    println!("✅ Registry initialized\n");

    // Demo 1: Configure LocalProvider
    println!("📝 Demo 1: Configure LocalProvider");
    println!("───────────────────────────────────────────────────────────");
    let provider = configure_local_provider()?;
    registry.register_provider(Arc::new(provider));
    println!();

    // Demo 2: Discover repositories
    println!("🔎 Demo 2: Discover Repositories");
    println!("───────────────────────────────────────────────────────────");
    let discovered_count = discover_repositories(&registry).await?;
    println!();

    // Demo 3: List discovered repositories
    println!("📚 Demo 3: List Discovered Repositories");
    println!("───────────────────────────────────────────────────────────");
    list_repositories(&registry).await?;
    println!();

    // Demo 4: Search repositories
    println!("🔍 Demo 4: Search Repositories");
    println!("───────────────────────────────────────────────────────────");
    search_repositories(&registry).await?;
    println!();

    // Demo 5: Get repository details
    if discovered_count > 0 {
        println!("📖 Demo 5: Repository Details");
        println!("───────────────────────────────────────────────────────────");
        show_repository_details(&registry).await?;
        println!();
    }

    println!("═══════════════════════════════════════════════════════════");
    println!("✨ Discovery complete!");
    println!("\n💡 Key Features Demonstrated:");
    println!("   ✓ LocalProvider configuration");
    println!("   ✓ Automatic VCS detection (Git, Hg, Bzr, Fossil)");
    println!("   ✓ Parallel filesystem scanning");
    println!("   ✓ Metadata extraction (remote, branch, state)");
    println!("   ✓ Exclusion patterns");
    println!("   ✓ Integration with RepositoryRegistry");
    println!("   ✓ Search and retrieval");

    Ok(())
}

fn configure_local_provider() -> anyhow::Result<LocalProvider> {
    // Determine scan paths
    let scan_paths: Vec<PathBuf> = if let Ok(workspace) = env::var("AH_WORKSPACE") {
        vec![PathBuf::from(workspace)]
    } else {
        // Default: scan current directory and common code locations
        let mut paths = vec![env::current_dir()?];

        // Try to expand common code directories
        for candidate in ["~/code", "~/projects", "~/repos"] {
            if let Ok(expanded) = shellexpand::full(candidate) {
                let path = PathBuf::from(expanded.as_ref());
                if path.exists() {
                    paths.push(path);
                }
            }
        }
        paths
    };

    println!("   📂 Scan paths:");
    for path in &scan_paths {
        println!("      • {}", path.display());
    }
    println!();

    // Configure with common exclusions
    let exclude_patterns = vec![
        "node_modules".to_string(),
        "target".to_string(),
        ".cargo".to_string(),
        ".npm".to_string(),
        ".cache".to_string(),
        "vendor".to_string(),
        "build".to_string(),
        "dist".to_string(),
        ".next".to_string(),
        ".nuxt".to_string(),
        "__pycache__".to_string(),
        ".venv".to_string(),
        "venv".to_string(),
    ];

    println!("   ⚙️  Configuration:");
    println!("      Max depth: 4");
    println!("      Follow symlinks: false");
    println!(
        "      Exclude patterns: {} patterns",
        exclude_patterns.len()
    );
    println!();

    Ok(LocalProvider::new(scan_paths)
        .with_max_depth(4)
        .with_exclude_patterns(exclude_patterns)
        .with_follow_symlinks(false))
}

async fn discover_repositories(registry: &RepositoryRegistry) -> anyhow::Result<usize> {
    println!("   🔍 Starting discovery...");
    let start = std::time::Instant::now();

    let count = registry.discover_all().await?;

    let duration = start.elapsed();
    println!("   ✅ Discovery complete!");
    println!("      Repositories found: {}", count);
    println!("      Time elapsed: {:?}", duration);
    println!("      Cache size: {}", registry.cache_size());

    Ok(count)
}

async fn list_repositories(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    let repos = registry.list_all().await?;

    if repos.is_empty() {
        println!("   ℹ️  No repositories discovered");
        println!("      Try setting AH_WORKSPACE environment variable");
        println!("      or ensure you have Git repositories in:");
        println!("      • Current directory");
        println!("      • ~/code");
        println!("      • ~/projects");
        println!("      • ~/repos");
        return Ok(());
    }

    println!("   📊 Total repositories: {}", repos.len());
    println!();

    // Group by VCS type
    let mut by_vcs = std::collections::HashMap::new();
    for repo in &repos {
        *by_vcs.entry(format!("{:?}", repo.vcs_type)).or_insert(0) += 1;
    }

    println!("   📈 By VCS type:");
    for (vcs, count) in by_vcs {
        println!("      {} repositories: {}", vcs, count);
    }
    println!();

    // Show first 5 repositories
    println!("   📝 Sample repositories:");
    for (i, repo) in repos.iter().take(5).enumerate() {
        println!("      {}. {} ({:?})", i + 1, repo.name, repo.vcs_type);
        println!("         Path: {}", repo.path.display());
        if let Some(url) = &repo.remote_url {
            println!("         Remote: {}", url);
        }
        if let Some(branch) = &repo.current_branch {
            println!("         Branch: {}", branch);
        }
        println!("         State: {}", repo.state);
        println!();
    }

    if repos.len() > 5 {
        println!("      ... and {} more", repos.len() - 5);
    }

    Ok(())
}

async fn search_repositories(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    // Try searching for common terms
    let search_terms = vec!["agent", "harbor", "test", "cli", "api"];

    for term in search_terms {
        let results = registry.search(term).await?;
        if !results.is_empty() {
            println!("   🔎 Search '{}': {} result(s)", term, results.len());
            for repo in results.iter().take(3) {
                println!("      • {} ({})", repo.name, repo.path.display());
            }
            if results.len() > 3 {
                println!("      ... and {} more", results.len() - 3);
            }
            println!();
            break; // Show only first successful search
        }
    }

    Ok(())
}

async fn show_repository_details(registry: &RepositoryRegistry) -> anyhow::Result<()> {
    let repos = registry.list_all().await?;

    if let Some(repo) = repos.first() {
        println!("   📖 Detailed view of: {}", repo.name);
        println!("      ─────────────────────────────────────────────");
        println!("      ID: {}", repo.id);
        println!("      Path: {}", repo.path.display());
        println!("      VCS Type: {:?}", repo.vcs_type);
        println!("      State: {}", repo.state);

        if let Some(url) = &repo.remote_url {
            println!("      Remote URL: {}", url);
        }

        if let Some(branch) = &repo.current_branch {
            println!("      Current Branch: {}", branch);
        }

        if !repo.metadata.is_empty() {
            println!("      Metadata:");
            for (key, value) in &repo.metadata {
                println!("         {}: {}", key, value);
            }
        }

        // Show a few more interesting repos if available
        println!();
        if repos.len() > 1 {
            println!("   📚 Additional repositories:");
            for (i, repo) in repos.iter().skip(1).take(3).enumerate() {
                println!(
                    "      {}. {} ({:?}) - {}",
                    i + 2,
                    repo.name,
                    repo.vcs_type,
                    repo.path.display()
                );
            }
        }
    }

    Ok(())
}
