#!/usr/bin/env bash
# Manual test script for repository catalog implementation
# Run from project root: ./crates/ah-repo-providers/test-manual.sh

set -euo pipefail

cd "$(dirname "$0")/../.."

echo "════════════════════════════════════════════════════════════"
echo "  Manual Test: Repository Catalog Implementation"
echo "════════════════════════════════════════════════════════════"
echo

echo "📦 Building ah-core and ah-repo-providers..."
cargo build -p ah-core -p ah-repo-providers --lib -q
echo "✅ Build successful"
echo

echo "🧪 Running unit tests..."
cargo test -p ah-core -p ah-repo-providers --lib -q
echo "✅ All tests passed"
echo

echo "📊 Test Summary:"
echo "  • RepositoryInfo: Data structure ✓"
echo "  • RepositoryState: Enum with Display ✓"
echo "  • RepositoryProvider: Trait definition ✓"
echo "  • FilesystemProvider: Skeleton implementation ✓"
echo

echo "💡 Manual verification points:"
echo "  1. RepositoryInfo can be created with new()"
echo "  2. Metadata can be added via insert_metadata()"
echo "  3. Timestamps are tracked (created_at, updated_at, last_accessed)"
echo "  4. Full serde serialization/deserialization works"
echo "  5. FilesystemProvider implements all trait methods"
echo "  6. Provider name() returns 'filesystem'"
echo "  7. check_access() verifies directory exists"
echo "  8. refresh() updates last_accessed timestamp"
echo

echo "📝 Quick API usage example:"
cat <<'EOF'

use ah_core::{RepositoryInfo, RepositoryProvider};
use ah_repo::VcsType;
use ah_repo_providers::FilesystemProvider;
use std::path::PathBuf;

// Create repository info
let repo = RepositoryInfo::new(
    "my-repo".to_string(),
    "My Repository".to_string(),
    PathBuf::from("/path/to/repo"),
    VcsType::Git,
);

// Create provider
let provider = FilesystemProvider::new(vec![
    PathBuf::from("/home/user/projects")
]);

// Use provider methods
let repos = provider.list_repositories().await?;
let accessible = provider.check_access(&repo).await?;
provider.refresh(&mut repo).await?;

EOF

echo "════════════════════════════════════════════════════════════"
echo "✨ Manual test complete!"
echo "════════════════════════════════════════════════════════════"
