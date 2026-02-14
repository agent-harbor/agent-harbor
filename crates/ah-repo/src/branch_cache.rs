// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch caching layer for VCS repository operations.
//!
//! This module provides a caching wrapper around `VcsRepo` branch operations
//! to reduce the overhead of repeated VCS queries. The cache supports:
//!
//! - Configurable TTL (time-to-live) for cached entries
//! - Manual cache invalidation
//! - Force refresh to bypass the cache
//!
//! # Architecture
//!
//! The cache wraps a `VcsRepo` and maintains an in-memory cache of branch
//! information. When a cache miss occurs or the cache is stale, the cache
//! delegates to the underlying `VcsRepo` to fetch fresh data.
//!
//! # Thread Safety
//!
//! The cache uses `RwLock` internally and is safe for concurrent access
//! from multiple threads.
//!
//! # Example
//!
//! ```ignore
//! use ah_repo::{VcsRepo, BranchCache, BranchCacheConfig};
//! use std::time::Duration;
//!
//! let repo = VcsRepo::new(".")?;
//! let config = BranchCacheConfig {
//!     ttl: Duration::from_secs(300), // 5 minutes
//! };
//! let cache = BranchCache::new(repo, config);
//!
//! // First call fetches from VCS
//! let branches = cache.list_branches_with_info(false)?;
//!
//! // Second call returns cached data (if within TTL)
//! let branches_cached = cache.list_branches_with_info(false)?;
//!
//! // Force refresh bypasses the cache
//! let branches_fresh = cache.list_branches_with_info(true)?;
//! ```

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use crate::branch::VcsBranchInfo;
use crate::error::VcsResult;
use crate::repo::VcsRepo;

/// Configuration for the branch cache.
#[derive(Debug, Clone)]
pub struct BranchCacheConfig {
    /// Time-to-live for cached branch information.
    ///
    /// After this duration, cached data is considered stale and will be
    /// refreshed on the next access.
    ///
    /// Default: 5 minutes (300 seconds)
    pub ttl: Duration,
}

impl Default for BranchCacheConfig {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(300), // 5 minutes
        }
    }
}

/// Internal cache entry storing data with a timestamp.
struct CacheEntry<T> {
    data: T,
    cached_at: Instant,
}

impl<T> CacheEntry<T> {
    fn new(data: T) -> Self {
        Self {
            data,
            cached_at: Instant::now(),
        }
    }

    fn is_stale(&self, ttl: Duration) -> bool {
        self.cached_at.elapsed() > ttl
    }
}

/// A caching wrapper around `VcsRepo` for branch operations.
///
/// This struct provides cached access to branch information, reducing
/// the overhead of repeated VCS queries for the same data.
pub struct BranchCache {
    repo: VcsRepo,
    config: BranchCacheConfig,
    /// Cache for list_branches_with_info result
    branch_list_cache: RwLock<Option<CacheEntry<Vec<VcsBranchInfo>>>>,
    /// Cache for individual branch info lookups (branch_name -> info)
    branch_info_cache: RwLock<HashMap<String, CacheEntry<VcsBranchInfo>>>,
    /// Cache for merged branches list
    merged_branches_cache: RwLock<Option<CacheEntry<Vec<String>>>>,
}

impl BranchCache {
    /// Create a new branch cache wrapping the given repository.
    ///
    /// # Arguments
    ///
    /// * `repo` - The VCS repository to cache operations for
    /// * `config` - Configuration for cache behavior
    pub fn new(repo: VcsRepo, config: BranchCacheConfig) -> Self {
        Self {
            repo,
            config,
            branch_list_cache: RwLock::new(None),
            branch_info_cache: RwLock::new(HashMap::new()),
            merged_branches_cache: RwLock::new(None),
        }
    }

    /// Create a new branch cache with default configuration.
    pub fn new_with_defaults(repo: VcsRepo) -> Self {
        Self::new(repo, BranchCacheConfig::default())
    }

    /// Get a reference to the underlying repository.
    pub fn repo(&self) -> &VcsRepo {
        &self.repo
    }

    /// Get the cache configuration.
    pub fn config(&self) -> &BranchCacheConfig {
        &self.config
    }

    /// Invalidate all cached data.
    ///
    /// The next access to any cached operation will fetch fresh data
    /// from the VCS.
    pub fn invalidate(&self) {
        if let Ok(mut cache) = self.branch_list_cache.write() {
            *cache = None;
        }
        if let Ok(mut cache) = self.branch_info_cache.write() {
            cache.clear();
        }
        if let Ok(mut cache) = self.merged_branches_cache.write() {
            *cache = None;
        }
    }

    /// Invalidate cached data for a specific branch.
    ///
    /// This also invalidates the branch list cache since the individual
    /// branch data may have changed.
    pub fn invalidate_branch(&self, branch_name: &str) {
        if let Ok(mut cache) = self.branch_info_cache.write() {
            cache.remove(branch_name);
        }
        // Also invalidate the list cache since branch data changed
        if let Ok(mut cache) = self.branch_list_cache.write() {
            *cache = None;
        }
        // Merged status might have changed too
        if let Ok(mut cache) = self.merged_branches_cache.write() {
            *cache = None;
        }
    }

    /// List all branches with detailed metadata, using the cache.
    ///
    /// # Arguments
    ///
    /// * `force_refresh` - If true, bypass the cache and fetch fresh data
    ///
    /// # Returns
    ///
    /// A vector of branch information for all local branches.
    pub fn list_branches_with_info(&self, force_refresh: bool) -> VcsResult<Vec<VcsBranchInfo>> {
        // Check cache first (unless forcing refresh)
        if !force_refresh {
            if let Ok(cache) = self.branch_list_cache.read() {
                if let Some(entry) = cache.as_ref() {
                    if !entry.is_stale(self.config.ttl) {
                        return Ok(entry.data.clone());
                    }
                }
            }
        }

        // Fetch fresh data from VCS
        let branches = self.repo.list_branches_with_info()?;

        // Update cache
        if let Ok(mut cache) = self.branch_list_cache.write() {
            *cache = Some(CacheEntry::new(branches.clone()));
        }

        // Also populate the individual branch cache
        if let Ok(mut cache) = self.branch_info_cache.write() {
            for branch in &branches {
                cache.insert(branch.name.clone(), CacheEntry::new(branch.clone()));
            }
        }

        Ok(branches)
    }

    /// Get detailed information about a specific branch, using the cache.
    ///
    /// # Arguments
    ///
    /// * `name` - The branch name to look up
    /// * `force_refresh` - If true, bypass the cache and fetch fresh data
    ///
    /// # Returns
    ///
    /// Detailed metadata about the specified branch.
    pub fn get_branch_info(&self, name: &str, force_refresh: bool) -> VcsResult<VcsBranchInfo> {
        // Check cache first (unless forcing refresh)
        if !force_refresh {
            if let Ok(cache) = self.branch_info_cache.read() {
                if let Some(entry) = cache.get(name) {
                    if !entry.is_stale(self.config.ttl) {
                        return Ok(entry.data.clone());
                    }
                }
            }
        }

        // Fetch fresh data from VCS
        let branch_info = self.repo.get_branch_info(name)?;

        // Update cache
        if let Ok(mut cache) = self.branch_info_cache.write() {
            cache.insert(name.to_string(), CacheEntry::new(branch_info.clone()));
        }

        Ok(branch_info)
    }

    /// Get a list of branches merged into the default branch, using the cache.
    ///
    /// # Arguments
    ///
    /// * `force_refresh` - If true, bypass the cache and fetch fresh data
    ///
    /// # Returns
    ///
    /// A vector of branch names that have been merged.
    pub fn get_merged_branches(&self, force_refresh: bool) -> VcsResult<Vec<String>> {
        // Check cache first (unless forcing refresh)
        if !force_refresh {
            if let Ok(cache) = self.merged_branches_cache.read() {
                if let Some(entry) = cache.as_ref() {
                    if !entry.is_stale(self.config.ttl) {
                        return Ok(entry.data.clone());
                    }
                }
            }
        }

        // Fetch fresh data from VCS
        let merged = self.repo.get_merged_branches()?;

        // Update cache
        if let Ok(mut cache) = self.merged_branches_cache.write() {
            *cache = Some(CacheEntry::new(merged.clone()));
        }

        Ok(merged)
    }

    /// Check if a branch is stale.
    ///
    /// This method does NOT cache the result since staleness can change
    /// over time without any VCS operations.
    ///
    /// # Arguments
    ///
    /// * `name` - The branch name to check
    /// * `days` - Number of days after which a branch is considered stale
    pub fn is_branch_stale(&self, name: &str, days: u32) -> VcsResult<bool> {
        // We could use cached commit time if available, but for simplicity
        // we always query the VCS to ensure accurate staleness detection
        self.repo.is_branch_stale(name, days)
    }

    /// Get ahead/behind counts for a branch relative to a base.
    ///
    /// This method does NOT cache the result since the counts can change
    /// frequently as commits are made.
    ///
    /// # Arguments
    ///
    /// * `branch` - The branch to compare
    /// * `base` - The base branch to compare against
    pub fn get_ahead_behind(&self, branch: &str, base: &str) -> VcsResult<(usize, usize)> {
        self.repo.get_ahead_behind(branch, base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_branch_cache_config_default() {
        let config = BranchCacheConfig::default();
        assert_eq!(config.ttl, Duration::from_secs(300));
    }

    #[test]
    fn test_cache_entry_is_stale() {
        let entry = CacheEntry::new("test data");
        let short_ttl = Duration::from_millis(1);
        let long_ttl = Duration::from_secs(60);

        // Entry should not be stale immediately with long TTL
        assert!(!entry.is_stale(long_ttl));

        // Wait a bit and check with short TTL
        std::thread::sleep(Duration::from_millis(5));
        assert!(entry.is_stale(short_ttl));
    }
}
