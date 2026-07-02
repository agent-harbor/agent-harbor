#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Interactive demo of the repository catalog API
# Run: ./crates/ah-repo-providers/demo-interactive.sh

set -euo pipefail

TARGET_ROOT="${CARGO_TARGET_DIR:-target}"

cd "$(dirname "$0")/../.."

echo "🎯 Creating interactive demo..."
echo

# Create a temporary test program
cat >/tmp/repo_catalog_demo.rs <<'RUST'
use ah_core::{RepositoryInfo, RepositoryProvider, RepositoryState};
use ah_repo::VcsType;
use ah_repo_providers::FilesystemProvider;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    println!("\n════════════════════════════════════════════════════════════");
    println!("  Repository Catalog API Demo");
    println!("════════════════════════════════════════════════════════════\n");

    // 1. Create a RepositoryInfo manually
    println!("📝 1. Creating RepositoryInfo manually...\n");
    
    let mut repo = RepositoryInfo::new(
        "example-repo-001".to_string(),
        "Example Repository".to_string(),
        PathBuf::from("/tmp/example-repo"),
        VcsType::Git,
    );
    
    println!("   ID:      {}", repo.id);
    println!("   Name:    {}", repo.name);
    println!("   Path:    {}", repo.path.display());
    println!("   VCS:     {:?}", repo.vcs_type);
    println!("   State:   {}", repo.state);
    
    // 2. Add metadata
    println!("\n📊 2. Adding custom metadata...\n");
    
    repo.set_metadata("language".to_string(), "Rust".to_string());
    repo.set_metadata("team".to_string(), "Platform".to_string());
    repo.remote_url = Some("https://github.com/example/repo.git".to_string());
    repo.current_branch = Some("main".to_string());
    
    for (key, value) in &repo.metadata {
        println!("   {} = {}", key, value);
    }
    if let Some(ref remote) = repo.remote_url {
        println!("   remote_url = {}", remote);
    }
    if let Some(ref branch) = repo.current_branch {
        println!("   current_branch = {}", branch);
    }
    
    // 3. Serialize to JSON
    println!("\n💾 3. Serializing to JSON...\n");
    
    let json = serde_json::to_string_pretty(&repo)?;
    println!("{}", json);
    
    // 4. Create a provider
    println!("\n🔧 4. Creating FilesystemProvider...\n");
    
    let provider = FilesystemProvider::new(vec![
        PathBuf::from("/tmp"),
        PathBuf::from("/home"),
    ]).with_max_depth(2);
    
    println!("   Provider name: {}", provider.name());
    println!("   Search paths:  2");
    println!("   Max depth:     2");
    
    // 5. Test provider methods
    println!("\n🧪 5. Testing provider methods...\n");
    
    let accessible = provider.check_access(&repo).await?;
    println!("   check_access():  {}", if accessible { "✅" } else { "❌" });
    
    let repos = provider.list_repositories().await?;
    println!("   list_repositories(): {} repos (stub)", repos.len());
    
    let found = provider.get_repository("example-repo-001").await?;
    println!("   get_repository(): {}", if found.is_some() { "Found" } else { "Not found (stub)" });
    
    provider.refresh(&mut repo).await?;
    println!("   refresh(): ✅ Updated last_accessed");
    
    // 6. Demonstrate state transitions
    println!("\n🔄 6. Repository states...\n");
    
    let states = [
        RepositoryState::Healthy,
        RepositoryState::Dirty,
        RepositoryState::Inaccessible,
        RepositoryState::Unknown,
    ];
    
    for state in &states {
        println!("   {} - {}", state, match state {
            RepositoryState::Healthy => "All good",
            RepositoryState::Dirty => "Uncommitted changes",
            RepositoryState::Inaccessible => "Cannot access",
            RepositoryState::Unknown => "State not determined",
        });
    }
    
    println!("\n════════════════════════════════════════════════════════════");
    println!("✨ Demo complete!");
    println!("════════════════════════════════════════════════════════════\n");
    
    Ok(())
}
RUST

echo "📦 Compiling demo..."
rustc --edition 2021 \
  -L $TARGET_ROOT/debug/deps \
  --extern ah_core=$TARGET_ROOT/debug/libah_core.rlib \
  --extern ah_repo=$TARGET_ROOT/debug/libah_repo.rlib \
  --extern ah_repo_providers=$TARGET_ROOT/debug/libah_repo_providers.rlib \
  --extern tokio=$TARGET_ROOT/debug/deps/libtokio-*.rlib \
  --extern anyhow=$TARGET_ROOT/debug/deps/libanyhow-*.rlib \
  --extern serde_json=$TARGET_ROOT/debug/deps/libserde_json-*.rlib \
  /tmp/repo_catalog_demo.rs \
  -o /tmp/repo_catalog_demo 2>/dev/null || {

  echo "⚠️  Direct compilation failed. Using cargo run instead..."
  echo

  # Fallback: create a temp crate
  mkdir -p /tmp/repo_demo
  cd /tmp/repo_demo

  cat >Cargo.toml <<'EOF'
[package]
name = "repo-demo"
version = "0.1.0"
edition = "2021"

[dependencies]
ah-core = { path = "/home/emilivanichkov/code/repos/metacraft-labs/blocksense/ah-tmp/crates/ah-core" }
ah-repo = { path = "/home/emilivanichkov/code/repos/metacraft-labs/blocksense/ah-tmp/crates/ah-repo" }
ah-repo-providers = { path = "/home/emilivanichkov/code/repos/metacraft-labs/blocksense/ah-tmp/crates/ah-repo-providers" }
tokio = { version = "1", features = ["full"] }
anyhow = "1.0"
serde_json = "1.0"
EOF

  mkdir -p src
  cp /tmp/repo_catalog_demo.rs src/main.rs

  cargo run -q

  exit 0
}

echo "✅ Compilation successful"
echo

echo "🚀 Running demo..."
echo
/tmp/repo_catalog_demo

rm -f /tmp/repo_catalog_demo /tmp/repo_catalog_demo.rs
