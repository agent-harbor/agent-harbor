// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common workload generators for benchmarks.
//!
//! These simulate typical AI agent file I/O patterns:
//! - Sequential file creation (agent writes source files)
//! - Random reads of current state (build tools, linters)
//! - Snapshot + branch + modify (checkpoint before risky change)
//! - Many small files (node_modules, .git objects)

use agentharborfs_core::device_allocator::DeviceAllocatorBackend;
use agentharborfs_core::storage::StorageBackend;
use agentharborfs_core::types::BranchId;

/// Create N files of the given size, returning their ContentIds.
pub fn create_files(
    alloc: &DeviceAllocatorBackend,
    count: usize,
    file_size: u64,
) -> Vec<agentharborfs_core::types::ContentId> {
    let branch = BranchId::default();
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        let id = alloc.allocate(&[]).unwrap();
        // Simulate writing the file by allocating extents
        if file_size > 0 {
            let _ = alloc.blockmap_file(branch, id, 0, file_size, true).unwrap();
            alloc.complete_io(id, 0, file_size);
        }
        ids.push(id);
    }
    ids
}

/// Read pattern: resolve extents for random files at random offsets.
pub fn random_reads(
    alloc: &DeviceAllocatorBackend,
    ids: &[agentharborfs_core::types::ContentId],
    file_size: u64,
    count: usize,
) {
    let branch = BranchId::default();
    for i in 0..count {
        let id = ids[i % ids.len()];
        let offset = ((i * 7919) as u64 % file_size) & !(4096 - 1);
        let _ = alloc.blockmap_file(branch, id, offset, 4096, false);
    }
}

/// Snapshot + branch pattern: clone all files via COW.
pub fn snapshot_and_branch(
    alloc: &DeviceAllocatorBackend,
    ids: &[agentharborfs_core::types::ContentId],
) -> Vec<agentharborfs_core::types::ContentId> {
    ids.iter().map(|&id| alloc.clone_cow(id).unwrap()).collect()
}

/// Workload parameters for the NILFS2 comparison benchmark.
#[derive(Debug, Clone)]
pub struct FioWorkload {
    pub name: &'static str,
    /// fio --rw parameter
    pub rw: &'static str,
    /// Block size
    pub bs: &'static str,
    /// Total I/O size
    pub size: &'static str,
    /// Number of files (fio --nrfiles)
    pub nrfiles: u32,
    /// Number of jobs
    pub numjobs: u32,
}

/// Standard workloads that model AI agent file I/O patterns.
pub const AGENT_WORKLOADS: &[FioWorkload] = &[
    FioWorkload {
        name: "sequential-write-source-files",
        rw: "write",
        bs: "4k",
        size: "64k",
        nrfiles: 500,
        numjobs: 1,
    },
    FioWorkload {
        name: "random-read-current-state",
        rw: "randread",
        bs: "4k",
        size: "100M",
        nrfiles: 1,
        numjobs: 4,
    },
    FioWorkload {
        name: "mixed-rw-build-process",
        rw: "randrw",
        bs: "4k",
        size: "50M",
        nrfiles: 100,
        numjobs: 2,
    },
    FioWorkload {
        name: "many-small-files",
        rw: "write",
        bs: "256",
        size: "1k",
        nrfiles: 10000,
        numjobs: 1,
    },
];
