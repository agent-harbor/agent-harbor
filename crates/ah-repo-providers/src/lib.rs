// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Repository discovery and metadata providers for Agent Harbor.
//!
//! This crate provides repository discovery mechanisms for finding and cataloging
//! VCS repositories across different sources (local filesystem, remote providers, etc.).
//!
//! # Overview
//!
//! The crate includes:
//!
//! ## Repository Providers
//!
//! - **LocalProvider**: Scans directories for VCS repositories
//! - **ConfigurationProvider**: Loads repos from configuration files (planned)
//! - **DatabaseProvider**: Retrieves cached repository metadata (planned)
//!
//! ## Re-exports
//!
//! For convenience, this crate re-exports VCS types from `ah-repo`:
//! - `VcsRepo`, `VcsType`, `VcsError`, `VcsResult`, `FileStream`
//!
//! And repository types from `ah-core`:
//! - `RepositoryInfo`, `RepositoryProvider`, `RepositoryState`
//!
//! # Example
//!
//! ```rust,no_run
//! use ah_repo_providers::{LocalProvider, VcsRepo, VcsType};
//! use ah_core::RepositoryProvider;
//!
//! # async fn example() -> anyhow::Result<()> {
//! // Discover repositories
//! let provider = LocalProvider::new(vec!["/workspace".into()]);
//! let repos = provider.list_repositories().await?;
//!
//! // Work with a specific repository
//! let repo = VcsRepo::new("/path/to/repo")?;
//! let branch = repo.current_branch()?;
//! # Ok(())
//! # }
//! ```

// Re-export VCS types from ah-repo for convenience
pub use ah_repo::{FileStream, VcsError, VcsRepo, VcsResult, VcsType, test_helpers};

// Re-export core types from ah-core
pub use ah_core::{RepositoryInfo, RepositoryProvider, RepositoryState};

// Provider modules
mod local;
// mod configuration;
// mod database;
// mod recently_used;

// Re-export provider implementations
pub use local::LocalProvider;
// pub use configuration::ConfigurationProvider;
// pub use database::DatabaseProvider;
// pub use recently_used::RecentlyUsedProvider;

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn test_crate_compiles() {
        // Smoke test to verify the crate structure is correct
        // This test intentionally does nothing - it just ensures the crate compiles
    }
}
