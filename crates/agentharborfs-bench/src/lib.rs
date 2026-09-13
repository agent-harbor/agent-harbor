// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Benchmark utilities for AgentHarborFS device allocator.
//!
//! This crate provides:
//! - Criterion benchmarks comparing our DeviceAllocator's ExtentMap (sorted Vec)
//!   against NILFS2-derived B-tree operations (via `btree-ondisk` crate)
//! - A Linux-only binary (`nilfs2-vs-agentharborfs`) that benchmarks mounted NILFS2
//!   against our Rust allocator doing equivalent I/O patterns

pub mod workloads;
