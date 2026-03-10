// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compile-time verification that `StartingPointProvider` trait is well-formed
//! and can be used as a trait object.

use ah_domain_types::starting_point::{
    StartingPoint, StartingPointId, StartingPointKind, StorageStats,
};
use ah_starting_point::StartingPointProvider;
use anyhow::Result;
use async_trait::async_trait;

/// A minimal implementation that verifies the trait can be implemented.
struct TestProvider;

#[async_trait]
impl StartingPointProvider for TestProvider {
    async fn list(&self, _repo_url: &str) -> Result<Vec<StartingPoint>> {
        Ok(vec![])
    }

    async fn find(
        &self,
        _repo_url: &str,
        _commit: &str,
        _kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>> {
        Ok(None)
    }

    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint> {
        anyhow::bail!("starting point not found: {id}")
    }

    async fn storage_stats(&self) -> Result<StorageStats> {
        Ok(StorageStats {
            total_size_bytes: 0,
            starting_point_count: 0,
            oldest_age: None,
            per_repo: vec![],
        })
    }
}

/// Verify the trait is object-safe (can be used as `dyn StartingPointProvider`).
#[test]
fn test_starting_point_provider_trait_compiles() {
    let provider: Box<dyn StartingPointProvider> = Box::new(TestProvider);
    // The fact that this compiles proves:
    // 1. The trait is implementable
    // 2. The trait is object-safe (can be used as dyn)
    // 3. All required bounds (Send + Sync) are satisfied
    let _ = provider;
}
