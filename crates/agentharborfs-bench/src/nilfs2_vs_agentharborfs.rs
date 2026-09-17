// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // benchmark binary outputs results to stdout

//! NILFS2 vs AgentHarborFS DeviceAllocator comparison benchmark.
//!
//! This binary runs equivalent I/O workloads on:
//! 1. A mounted NILFS2 filesystem (requires Linux + nilfs-utils)
//! 2. Our Rust DeviceAllocator (user-space, no kernel involvement)
//!
//! Usage (Linux only):
//!   # Set up NILFS2 test filesystem:
//!   dd if=/dev/zero of=/tmp/nilfs-bench.img bs=1M count=512
//!   mkfs.nilfs2 /tmp/nilfs-bench.img
//!   mkdir -p /tmp/nilfs-bench-mount
//!   sudo mount -o loop /tmp/nilfs-bench.img /tmp/nilfs-bench-mount
//!   sudo chown $USER /tmp/nilfs-bench-mount
//!
//!   # Run the benchmark:
//!   cargo run -p agentharborfs-bench --bin nilfs2-vs-agentharborfs -- \
//!     --nilfs-dir /tmp/nilfs-bench-mount \
//!     --tmpdir /tmp/agentharborfs-bench
//!
//! The benchmark compares:
//! - Sequential file creation (many small files)
//! - Sequential write throughput (large file, 4KB blocks)
//! - Random read latency (after populating files)
//! - Snapshot overhead (NILFS2 checkpoint vs DeviceAllocator COW)
//! - Read performance after snapshot (current-state optimization)

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use agentharborfs_core::device_allocator::DeviceAllocatorBackend;
use agentharborfs_core::storage::StorageBackend;
use agentharborfs_core::types::BranchId;

fn main() {
    let args: Vec<String> = std::env::args().collect();

    let nilfs_dir = args
        .iter()
        .position(|a| a == "--nilfs-dir")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);

    let tmp_dir = args
        .iter()
        .position(|a| a == "--tmpdir")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/agentharborfs-bench"));

    fs::create_dir_all(&tmp_dir).unwrap();

    println!("=== AgentHarborFS DeviceAllocator vs NILFS2 Benchmark ===\n");

    // --- DeviceAllocator benchmarks (always runs) ---
    println!("--- DeviceAllocator (Rust user-space) ---\n");
    bench_device_allocator();

    // --- NILFS2 filesystem benchmarks (Linux only, requires mounted NILFS2) ---
    if let Some(ref dir) = nilfs_dir {
        if !dir.exists() {
            eprintln!(
                "NILFS2 directory {:?} does not exist. Skipping NILFS2 benchmarks.",
                dir
            );
            eprintln!("Set up with:");
            eprintln!("  dd if=/dev/zero of=/tmp/nilfs-bench.img bs=1M count=512");
            eprintln!("  mkfs.nilfs2 /tmp/nilfs-bench.img");
            eprintln!("  sudo mount -o loop /tmp/nilfs-bench.img {:?}", dir);
            return;
        }
        println!("\n--- NILFS2 (mounted filesystem) ---\n");
        bench_nilfs2_filesystem(dir);

        // Also benchmark a regular tmpfs/ext4 directory for baseline
        println!("\n--- tmpdir baseline ({:?}) ---\n", tmp_dir);
        bench_nilfs2_filesystem(&tmp_dir);
    } else {
        println!("\nSkipping NILFS2 benchmarks (no --nilfs-dir specified).");
        println!("On Linux, set up a NILFS2 filesystem and pass --nilfs-dir <path>.");
    }
}

fn bench_device_allocator() {
    let device_cap: u64 = 1 << 30; // 1GB
    let block_size: u64 = 4096;
    let branch = BranchId::default();

    // 1. Sequential file creation: 10,000 small files (256 bytes each)
    {
        let alloc = DeviceAllocatorBackend::new(device_cap, block_size);
        let start = Instant::now();
        let n = 10_000;
        for _ in 0..n {
            let id = alloc.allocate(&[]).unwrap();
            let _ = alloc.blockmap_file(branch, id, 0, 256, true).unwrap();
            alloc.complete_io(id, 0, 256);
        }
        let elapsed = start.elapsed();
        println!(
            "  create {} small files:     {:>8.2} ms  ({:.0} files/sec)",
            n,
            elapsed.as_secs_f64() * 1000.0,
            n as f64 / elapsed.as_secs_f64()
        );
    }

    // 2. Sequential write: 100MB in 4KB blocks
    {
        let alloc = DeviceAllocatorBackend::new(device_cap, block_size);
        let id = alloc.allocate(&[]).unwrap();
        let total = 100 * 1024 * 1024u64;
        let start = Instant::now();
        let mut offset = 0u64;
        while offset < total {
            let _ = alloc.blockmap_file(branch, id, offset, block_size, true).unwrap();
            offset += block_size;
        }
        alloc.complete_io(id, 0, total);
        let elapsed = start.elapsed();
        println!(
            "  seq write 100MB (4K blks): {:>8.2} ms  ({:.0} MB/sec metadata)",
            elapsed.as_secs_f64() * 1000.0,
            100.0 / elapsed.as_secs_f64()
        );
    }

    // 3. Random read: resolve extents for 100K random lookups
    {
        let alloc = DeviceAllocatorBackend::new(device_cap, block_size);
        // Create 100 files of 64KB each
        let mut ids = Vec::new();
        for _ in 0..100 {
            let id = alloc.allocate(&[]).unwrap();
            let _ = alloc.blockmap_file(branch, id, 0, 65536, true).unwrap();
            alloc.complete_io(id, 0, 65536);
            ids.push(id);
        }
        let n = 100_000;
        let start = Instant::now();
        for i in 0..n {
            let id = ids[i % ids.len()];
            let offset = ((i * 7919) as u64 % 65536) & !(block_size - 1);
            let _ = alloc.blockmap_file(branch, id, offset, block_size, false);
        }
        let elapsed = start.elapsed();
        println!(
            "  random read {}K lookups:  {:>8.2} ms  ({:.0} lookups/sec)",
            n / 1000,
            elapsed.as_secs_f64() * 1000.0,
            n as f64 / elapsed.as_secs_f64()
        );
    }

    // 4. COW snapshot: clone 1000 files
    {
        let alloc = DeviceAllocatorBackend::new(device_cap, block_size);
        let mut ids = Vec::new();
        for _ in 0..1000 {
            let id = alloc.allocate(&[]).unwrap();
            let _ = alloc.blockmap_file(branch, id, 0, 65536, true).unwrap();
            alloc.complete_io(id, 0, 65536);
            ids.push(id);
        }
        let start = Instant::now();
        let _clones: Vec<_> = ids.iter().map(|&id| alloc.clone_cow(id).unwrap()).collect();
        let elapsed = start.elapsed();
        println!(
            "  COW snapshot 1000 files:  {:>8.2} ms  ({:.0} clones/sec)",
            elapsed.as_secs_f64() * 1000.0,
            1000.0 / elapsed.as_secs_f64()
        );
    }
}

fn bench_nilfs2_filesystem(dir: &Path) {
    // 1. Sequential file creation: 10,000 small files
    {
        let subdir = dir.join("bench_create");
        let _ = fs::remove_dir_all(&subdir);
        fs::create_dir_all(&subdir).unwrap();
        let n = 10_000;
        let data = vec![0xABu8; 256];
        let start = Instant::now();
        for i in 0..n {
            let path = subdir.join(format!("file_{:05}", i));
            let mut f = fs::File::create(&path).unwrap();
            f.write_all(&data).unwrap();
        }
        let elapsed = start.elapsed();
        println!(
            "  create {} small files:     {:>8.2} ms  ({:.0} files/sec)",
            n,
            elapsed.as_secs_f64() * 1000.0,
            n as f64 / elapsed.as_secs_f64()
        );
        let _ = fs::remove_dir_all(&subdir);
    }

    // 2. Sequential write: 100MB in 4KB blocks
    {
        let path = dir.join("bench_seqwrite.bin");
        let data = vec![0x42u8; 4096];
        let total_blocks = 100 * 1024 * 1024 / 4096;
        let start = Instant::now();
        {
            let mut f = fs::File::create(&path).unwrap();
            for _ in 0..total_blocks {
                f.write_all(&data).unwrap();
            }
            f.sync_all().unwrap();
        }
        let elapsed = start.elapsed();
        println!(
            "  seq write 100MB (4K blks): {:>8.2} ms  ({:.0} MB/sec)",
            elapsed.as_secs_f64() * 1000.0,
            100.0 / elapsed.as_secs_f64()
        );
        let _ = fs::remove_file(&path);
    }

    // 3. Random read: 100K random 4KB reads from a 100MB file
    {
        let path = dir.join("bench_randread.bin");
        // Write file first
        {
            let data = vec![0x42u8; 4096];
            let mut f = fs::File::create(&path).unwrap();
            for _ in 0..(100 * 1024 * 1024 / 4096) {
                f.write_all(&data).unwrap();
            }
            f.sync_all().unwrap();
        }
        // Now random reads
        let n = 100_000;
        let file_size = 100 * 1024 * 1024u64;
        let mut buf = vec![0u8; 4096];
        let start = Instant::now();
        {
            use std::io::Read;
            use std::io::Seek;
            let mut f = fs::File::open(&path).unwrap();
            for i in 0..n {
                let offset = ((i * 7919) as u64 % file_size) & !(4096 - 1);
                f.seek(std::io::SeekFrom::Start(offset)).unwrap();
                f.read_exact(&mut buf).unwrap();
            }
        }
        let elapsed = start.elapsed();
        println!(
            "  random read {}K (4K blks): {:>8.2} ms  ({:.0} reads/sec)",
            n / 1000,
            elapsed.as_secs_f64() * 1000.0,
            n as f64 / elapsed.as_secs_f64()
        );
        let _ = fs::remove_file(&path);
    }

    // 4. Snapshot (NILFS2 checkpoint — requires nilfs_cleanerd or manual)
    // Note: NILFS2 checkpoints happen automatically; we can trigger one
    // via `mkcp` if nilfs-utils is installed.
    {
        // In-process `PATH` walk rather than a spawn of the external
        // `which(1)`, which need not exist in a minimal environment and whose
        // absence would otherwise read as "nilfs-utils is not installed".
        let has_mkcp = which::which("mkcp").is_ok();

        if has_mkcp {
            let start = Instant::now();
            let status = std::process::Command::new("mkcp").arg(dir).status().unwrap();
            let elapsed = start.elapsed();
            if status.success() {
                println!(
                    "  NILFS2 checkpoint (mkcp): {:>8.2} ms",
                    elapsed.as_secs_f64() * 1000.0
                );
            } else {
                println!("  NILFS2 checkpoint: mkcp failed (need root?)");
            }
        } else {
            println!("  NILFS2 checkpoint: skipped (mkcp not found, install nilfs-utils)");
        }
    }
}
