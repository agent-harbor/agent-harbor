// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Example: List repositories using FilesystemProvider
//!
//! This demonstrates the basic usage of the RepositoryProvider trait
//! and shows how to work with RepositoryInfo structures.
//!
//! Run with:
//! ```bash
//! cargo run --package ah-repo-providers --example list_repos -- /path/to/search
//! ```

use ah_core::{RepositoryInfo, RepositoryProvider};
use ah_repo::VcsType;
use ah_repo_providers::FilesystemProvider;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize logging
    tracing_subscriber::fmt()
        .with_target(false)
        .with_level(true)
        .init();

    println!("🔍 Repository Discovery Demo\n");
    println!("═══════════════════════════════════════════════════════════\n");

    // Get search paths from command line or use defaults
    let search_paths: Vec<PathBuf> = std::env::args()
        .skip(1)
        .map(PathBuf::from)
        .collect();

    let search_paths = if search_paths.is_empty() {
        // Default: search current directory
        vec![std::env::current_dir()?]
    } else {
        search_paths
    };

    println!("📂 Search paths:");
    for path in &search_paths {
        println!("   • {}", path.display());
    }
    println!();

    // Create provider
    let provider = FilesystemProvider::new(search_paths.clone())
        .with_max_depth(3);

    println!("🔧 Provider: {}", provider.name());
    println!();

    // List repositories
    println!("📋 Discovering repositories...\n");
    let repos = provider.list_repositories().await?;

    if repos.is_empty() {
        println!("⚠️  No repositories found");
        println!("\n💡 Note: The FilesystemProvider is currently a skeleton implementation.");
        println!("   Real scanning will be implemented in future milestones.");
        println!();
        
        // Demonstrate creating repository info manually
        println!("📝 Example: Creating RepositoryInfo manually\n");
        demo_manual_creation(&search_paths[0]).await?;
    } else {
        println!("✅ Found {} repositories:\n", repos.len());
        for (i, repo) in repos.iter().enumerate() {
            print_repository_info(i + 1, repo);
        }
    }

    println!("\n═══════════════════════════════════════════════════════════");
    println!("✨ Demo complete!");

    Ok(())
}

/// Demonstrate creating and working with RepositoryInfo manually
async fn demo_manual_creation(base_path: &PathBuf) -> anyhow::Result<()> {
    let mut repo = RepositoryInfo::new(
        "example-repo-1".to_string(),
        "Example Repository".to_string(),
        base_path.join("example-repo"),
        VcsType::Git,
    );

    // Add some metadata
    repo.remote_url = Some("https://github.com/example/repo.git".to_string());
    repo.current_branch = Some("main".to_string());
    repo.insert_metadata("language".to_string(), "Rust".to_string());
    repo.insert_metadata("stars".to_string(), "1234".to_string());

    print_repository_info(1, &repo);

    // Demonstrate serialization
    println!("\n📦 Serialized JSON:");
    let json = serde_json::to_string_pretty(&repo)?;
    println!("{}\n", json);

    // Demonstrate provider check_access
    let provider = FilesystemProvider::new(vec![base_path.clone()]);
    let accessible = provider.check_access(&repo).await?;
    println!("🔐 Repository accessible: {}", if accessible { "✅ Yes" } else { "❌ No" });

    // Demonstrate refresh
    println!("\n🔄 Refreshing repository metadata...");
    let old_accessed = repo.last_accessed;
    provider.refresh(&mut repo).await?;
    let updated = repo.last_accessed > old_accessed;
    println!("   Last accessed updated: {}", if updated { "✅ Yes" } else { "❌ No" });

    Ok(())
}

/// Pretty-print repository information
fn print_repository_info(index: usize, repo: &RepositoryInfo) {
    println!("{}. {} ({})", index, repo.name, repo.id);
    println!("   Path:   {}", repo.path.display());
    println!("   VCS:    {:?}", repo.vcs_type);
    println!("   State:  {}", repo.state);
    
    if let Some(ref remote) = repo.remote_url {
        println!("   Remote: {}", remote);
    }
    
    if let Some(ref branch) = repo.current_branch {
        println!("   Branch: {}", branch);
    }
    
    if !repo.metadata.is_empty() {
        println!("   Metadata:");
        for (key, value) in &repo.metadata {
            println!("     • {} = {}", key, value);
        }
    }
    
    println!();
}
