// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the storage backends promise the core over them:
//!
//! * the volume the core reports (`FsCore::statfs`, `FsCore::stats`):
//!   `StorageBackend::capacity_bytes` "MUST fail allocations past `n`" when
//!   it is `Some(n)`, so the HostFs backend (the blobs of a persistent
//!   store), which enforces no capacity, cannot advertise one below what it
//!   already holds; and `StorageBackend::usage_bytes` is the exact content
//!   size "when the backend maintains exact accounting" (the in-memory
//!   backend does) and absent otherwise, never an invented figure;
//! * `fallocate` in allocate mode extends a HostFs blob shorter than
//!   `offset + len` to that size (`posix_fallocate(3)`).

use super::*;
use crate::storage::{HostFsBackend, StorageBackend};
use crate::types::{ContentId, FallocateMode};

/// Every byte of blob `id`, read until the end.
fn read_all(backend: &dyn StorageBackend, id: ContentId) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = backend.read(id, out.len() as u64, &mut buf).unwrap();
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// A persistent core keeps its content in HostFs blobs, which enforce no
/// capacity: after it accepted 10 000 bytes, neither `capacity_bytes` nor
/// the volume size `statfs` reports is smaller than that, and the usage
/// `stats` reports is either the exact content size or 0 ("Backends that
/// can't answer cheaply return `None` and are reported as 0").
///
/// Kills `storage.rs: replace StorageBackend::capacity_bytes -> Option<u64>
/// with Some(0)`, `storage.rs: replace StorageBackend::capacity_bytes ->
/// Option<u64> with Some(1)` and `storage.rs: replace
/// StorageBackend::usage_bytes -> Option<u64> with Some(1)`.
#[test]
fn a_hostfs_core_reports_no_capacity_below_what_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let core = FsCore::open_persistent(FsConfig {
        backstore: BackstoreMode::HostFs {
            root: dir.path().join("store"),
            prefer_native_snapshots: false,
        },
        ..FsConfig::default()
    })
    .expect("open a persistent core");
    let pid = core.register_process(1000, 1000, 0, 0);
    let content = vec![0x5a_u8; 10_000];
    let handle = core.create(&pid, Path::new("/data"), &super::rw_create()).unwrap();
    assert_eq!(
        core.write(&pid, handle, 0, &content).unwrap(),
        content.len()
    );
    core.close(&pid, handle).unwrap();
    let held = content.len() as u64;

    if let Some(capacity) = core.capacity_bytes() {
        assert!(
            capacity >= held,
            "capacity {capacity} advertised below the {held} bytes the core accepted"
        );
    }
    let statfs = core.statfs(&pid, Path::new("/")).unwrap();
    let volume = statfs.f_blocks * u64::from(statfs.f_frsize);
    assert!(
        volume >= held,
        "statfs reports a {volume}-byte volume holding {held} bytes"
    );
    let usage = core.stats().bytes_in_memory;
    assert!(
        usage == 0 || usage == held,
        "usage {usage} is neither the exact content size ({held}) nor unreported (0)"
    );
}

/// A scratch core keeps its content in the in-memory backend, which counts
/// every byte: writing 10 000 bytes to a new file raises the usage `stats`
/// reports by exactly that, and `statfs` reports the blocks the usage takes
/// as used.
///
/// Kills `storage.rs: replace <impl StorageBackend for
/// InMemoryBackend>::usage_bytes -> Option<u64> with Some(1)`.
#[test]
fn an_in_memory_core_counts_every_byte_it_holds() {
    let core = super::test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let before = core.stats().bytes_in_memory;
    let content = vec![0xa5_u8; 10_000];
    let handle = core.create(&pid, Path::new("/data"), &super::rw_create()).unwrap();
    assert_eq!(
        core.write(&pid, handle, 0, &content).unwrap(),
        content.len()
    );
    core.close(&pid, handle).unwrap();

    let after = core.stats().bytes_in_memory;
    assert_eq!(
        after - before,
        content.len() as u64,
        "usage after writing {} bytes",
        content.len()
    );
    let statfs = core.statfs(&pid, Path::new("/")).unwrap();
    assert_eq!(
        statfs.f_blocks - statfs.f_bfree,
        after.div_ceil(u64::from(statfs.f_frsize)),
        "statfs counts the blocks of the usage as used"
    );
}

/// Allocating past the end of a HostFs blob extends it to `offset + len`,
/// the new bytes reading as zeros after the old content; allocating inside
/// it changes nothing.
///
/// Kills `storage.rs: replace > with == in <impl StorageBackend for
/// HostFsBackend>::fallocate`.
#[test]
fn allocating_past_the_end_extends_a_hostfs_blob_with_zeros() {
    let dir = tempfile::tempdir().unwrap();
    let backend = HostFsBackend::new(dir.path().to_path_buf()).unwrap();
    let id = backend.allocate(b"head").unwrap();

    // Compared as (length, head, all-zero tail) so a failure prints three
    // short values rather than 8 KiB of bytes.
    let shape = |content: &[u8]| {
        let head = content[..content.len().min(4)].to_vec();
        let zero_tail = content.iter().skip(4).all(|&b| b == 0);
        (content.len(), head, zero_tail)
    };
    let extended = (8192, b"head".to_vec(), true);

    backend.fallocate(id, FallocateMode::Allocate, 4, 8188).unwrap();
    assert_eq!(
        shape(&read_all(&backend, id)),
        extended,
        "extended to offset + len"
    );

    backend.fallocate(id, FallocateMode::Allocate, 0, 16).unwrap();
    assert_eq!(
        shape(&read_all(&backend, id)),
        extended,
        "allocating inside the blob changes nothing"
    );
}
