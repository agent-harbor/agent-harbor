// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Benchmark: DeviceAllocator throughput for typical agent workloads.
//!
//! Measures allocation, COW clone, and extent resolution performance
//! under realistic AI agent file I/O patterns.

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

use agentharborfs_bench::workloads;
use agentharborfs_core::device_allocator::DeviceAllocatorBackend;

const DEVICE_CAPACITY: u64 = 1 << 30; // 1GB virtual device
const BLOCK_SIZE: u64 = 4096;

fn bench_file_creation(c: &mut Criterion) {
    let mut group = c.benchmark_group("file_creation");

    for &(count, size) in &[(100, 4096u64), (1000, 4096), (100, 65536), (10, 1 << 20)] {
        let label = format!("{}x{}B", count, size);
        group.bench_with_input(BenchmarkId::new("DeviceAllocator", &label), &(), |b, _| {
            b.iter(|| {
                let alloc = DeviceAllocatorBackend::new(DEVICE_CAPACITY, BLOCK_SIZE);
                let ids = workloads::create_files(&alloc, count, size);
                black_box(ids);
            });
        });
    }

    group.finish();
}

fn bench_random_reads(c: &mut Criterion) {
    let mut group = c.benchmark_group("random_reads");

    for &n_files in &[10, 100, 1000] {
        let alloc = DeviceAllocatorBackend::new(DEVICE_CAPACITY, BLOCK_SIZE);
        let ids = workloads::create_files(&alloc, n_files, 65536); // 64KB files

        group.bench_with_input(
            BenchmarkId::new("DeviceAllocator", n_files),
            &n_files,
            |b, _| {
                b.iter(|| {
                    workloads::random_reads(&alloc, &ids, 65536, 1000);
                });
            },
        );
    }

    group.finish();
}

fn bench_cow_snapshot(c: &mut Criterion) {
    let mut group = c.benchmark_group("cow_snapshot");

    for &n_files in &[10, 100, 1000] {
        let alloc = DeviceAllocatorBackend::new(DEVICE_CAPACITY, BLOCK_SIZE);
        let ids = workloads::create_files(&alloc, n_files, 65536);

        group.bench_with_input(
            BenchmarkId::new("DeviceAllocator", n_files),
            &n_files,
            |b, _| {
                b.iter(|| {
                    let clones = workloads::snapshot_and_branch(&alloc, &ids);
                    black_box(clones);
                });
            },
        );
    }

    group.finish();
}

fn bench_write_after_snapshot(c: &mut Criterion) {
    let mut group = c.benchmark_group("write_after_snapshot");

    let alloc = DeviceAllocatorBackend::new(DEVICE_CAPACITY, BLOCK_SIZE);
    let ids = workloads::create_files(&alloc, 100, 65536);
    // Snapshot: COW clone all files
    let branch_ids = workloads::snapshot_and_branch(&alloc, &ids);

    group.bench_function("100_files_overwrite_4K", |b| {
        let branch = agentharborfs_core::types::BranchId::default();
        b.iter(|| {
            // Write 4KB at offset 0 in each cloned file (triggers COW write path)
            for &id in &branch_ids {
                let _ = alloc.blockmap_file(branch, id, 0, 4096, true);
            }
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_file_creation,
    bench_random_reads,
    bench_cow_snapshot,
    bench_write_after_snapshot,
);
criterion_main!(benches);
