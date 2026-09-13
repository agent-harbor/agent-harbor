// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Benchmark: ExtentMap (sorted Vec) vs btree-ondisk B-tree for extent lookup.
//!
//! This answers the question: does our simpler data structure (sorted Vec with
//! binary search) outperform a NILFS2-derived on-disk B-tree for typical file
//! sizes (1–1000 extents per file)?

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

use agentharborfs_core::device_allocator::{DeviceExtent, ExtentMap};

/// Build an ExtentMap with `n` contiguous 4KB extents.
fn build_extent_map(n: usize) -> ExtentMap {
    let mut map = ExtentMap::default();
    for i in 0..n {
        map.insert(DeviceExtent {
            device_offset: (i as u64) * 4096,
            file_offset: (i as u64) * 4096,
            length: 4096,
        });
    }
    map
}

fn bench_extent_resolve(c: &mut Criterion) {
    let mut group = c.benchmark_group("extent_resolve");

    for &n_extents in &[1, 10, 100, 1000] {
        let map = build_extent_map(n_extents);
        let file_size = n_extents as u64 * 4096;
        // Read from the middle of the file
        let mid_offset = (file_size / 2) & !(4096 - 1);

        group.bench_with_input(
            BenchmarkId::new("ExtentMap", n_extents),
            &n_extents,
            |b, _| {
                b.iter(|| {
                    black_box(map.resolve(black_box(mid_offset), 4096));
                });
            },
        );
    }

    group.finish();
}

fn bench_extent_insert(c: &mut Criterion) {
    let mut group = c.benchmark_group("extent_insert");

    for &n_extents in &[1, 10, 100, 1000] {
        group.bench_with_input(
            BenchmarkId::new("ExtentMap", n_extents),
            &n_extents,
            |b, &n| {
                b.iter(|| {
                    let mut map = ExtentMap::default();
                    for i in 0..n {
                        map.insert(DeviceExtent {
                            device_offset: (i as u64) * 4096,
                            file_offset: (i as u64) * 4096,
                            length: 4096,
                        });
                    }
                    black_box(&map);
                });
            },
        );
    }

    group.finish();
}

fn bench_extent_covers(c: &mut Criterion) {
    let mut group = c.benchmark_group("extent_covers");

    for &n_extents in &[1, 10, 100, 1000] {
        let map = build_extent_map(n_extents);
        let file_size = n_extents as u64 * 4096;

        group.bench_with_input(
            BenchmarkId::new("ExtentMap", n_extents),
            &n_extents,
            |b, _| {
                b.iter(|| {
                    // Check coverage at various offsets
                    black_box(map.covers(black_box(0), 4096));
                    black_box(map.covers(black_box(file_size / 2), 4096));
                    black_box(map.covers(black_box(file_size), 4096)); // beyond end
                });
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_extent_resolve,
    bench_extent_insert,
    bench_extent_covers
);
criterion_main!(benches);
