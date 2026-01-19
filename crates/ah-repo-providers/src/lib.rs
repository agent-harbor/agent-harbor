// Copyright (C) 2024 Metacraft Labs
// SPDX-License-Identifier: Apache-2.0

//! Repository discovery and metadata providers for Agent Harbor.
//!
//! This crate implements the `RepositoryProvider` trait from `ah-core`,
//! providing pluggable mechanisms for discovering and managing repository
//! information across different sources.
//!
//! # Overview
//!
//! The crate includes several provider implementations:
//!
//! - **FilesystemProvider**: Scans directories for VCS repositories
//! - **ConfigurationProvider**: Loads repos from configuration files
//! - **DatabaseProvider**: Retrieves cached repository metadata
//! - **RecentlyUsedProvider**: Tracks recently accessed repositories
//!
//! # Example
//!
//! ```rust,no_run
//! use ah_repo_providers::FilesystemProvider;
//! use ah_core::RepositoryProvider;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let provider = FilesystemProvider::new(vec!["/workspace".into()]);
//! let repos = provider.list_repositories().await?;
//! # Ok(())
//! # }
//! ```

// Re-export core types
pub use ah_core::{RepositoryInfo, RepositoryProvider, RepositoryState};

// Provider modules (to be implemented in subsequent milestones)
mod filesystem;
// mod configuration;
// mod database;
// mod recently_used;

// Re-export provider implementations
pub use filesystem::FilesystemProvider;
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
