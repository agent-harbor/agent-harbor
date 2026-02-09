// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database utilities for Agent Harbor.
//!
//! This module provides database integration and utilities for Agent Harbor:
//!
//! - **Database Manager**: High-level database management for task and session persistence
//! - **Partition Management**: Creating and managing tenant-scoped partitions
//!   for improved query performance and data isolation (M13)
//! - **Read Replica Support**: Connection pool management with automatic
//!   read/write routing for PostgreSQL streaming replication (M13)
//!
//! # Modules
//!
//! - [`manager`]: Database manager for AH core operations
//! - [`partitions`]: PostgreSQL partition management for tenant isolation
//! - [`replica_pool`]: Read replica connection pool with automatic routing

pub mod manager;
pub mod partitions;
pub mod replica_pool;

// Re-export DatabaseManager as primary export
pub use manager::DatabaseManager;

// Re-export partition utilities
pub use partitions::{
    create_tenant_partition, drop_tenant_partition, partition_name_for_tenant, sanitize_tenant_id,
};

// Re-export replica pool utilities
pub use replica_pool::{PoolStats, ReplicaAwarePool, ReplicaConfig};
