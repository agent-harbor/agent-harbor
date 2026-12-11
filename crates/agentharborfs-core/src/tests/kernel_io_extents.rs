// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a file's bytes live on the backing device, for kernel-assisted I/O
//! (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 2
//! "Kernel-Assisted I/O").
//!
//! Two allocators answer that. The bump allocator keeps the bytes itself, in
//! a memory-mapped backing file, and reports the region each content
//! occupies there ([`StorageBackend::get_physical_extent`], which
//! [`FsCore::get_file_physical_extent`] turns into the extent of a byte range
//! of a file). The device allocator keeps no bytes: it hands out
//! block-aligned regions of a device from per-branch segments — each write
//! bumps the pointer by exactly what it adds (§ "Write Path") — resolves them
//! again for reads, through a copy-on-write clone to its base (§ "Read
//! Path"), and frees a branch's segments when the branch is discarded
//! (§ "Snapshot / Branch Lifecycle").

use super::*;
use crate::device_allocator::DeviceAllocatorBackend;
use crate::storage::StorageBackend;
use std::path::Path;

/// The block size both allocators align to here.
const BLOCK: u64 = 4096;

/// A core whose storage is a bump allocator over `device`, created here as a
/// 1 MiB backing file.
fn bump_core(device: &Path) -> FsCore {
    std::fs::File::create(device)
        .and_then(|file| file.set_len(1 << 20))
        .expect("create the backing file");
    let mut core = super::test_core();
    core.set_backstore_bump_allocator(device, BLOCK)
        .expect("switch the core to the bump allocator");
    core
}

/// Make `path` a new file holding `data`.
fn write_file(core: &FsCore, pid: &PID, path: &str, data: &[u8]) {
    let handle = core
        .create(pid, Path::new(path), &super::rw_create())
        .unwrap_or_else(|e| panic!("create {path}: {e:?}"));
    assert_eq!(
        core.write(pid, handle, 0, data)
            .unwrap_or_else(|e| panic!("write {path}: {e:?}")),
        data.len()
    );
    core.close(pid, handle).unwrap_or_else(|e| panic!("close {path}: {e:?}"));
}

/// Everything `path` holds, read through the core.
fn read_file(core: &FsCore, pid: &PID, path: &str) -> Vec<u8> {
    let handle = core
        .open(pid, Path::new(path), &super::ro())
        .unwrap_or_else(|e| panic!("open {path}: {e:?}"));
    let mut content = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = core
            .read(pid, handle, content.len() as u64, &mut buf)
            .unwrap_or_else(|e| panic!("read {path}: {e:?}"));
        if n == 0 {
            break;
        }
        content.extend_from_slice(&buf[..n]);
    }
    core.close(pid, handle).unwrap_or_else(|e| panic!("close {path}: {e:?}"));
    content
}

/// The bytes the backing file `device` holds in the extent
/// `(device_offset, length)`.
#[cfg(unix)]
fn device_bytes(device: &Path, (offset, length): (u64, u64)) -> Vec<u8> {
    let bytes = std::fs::read(device).expect("read the backing file");
    bytes[offset as usize..(offset + length) as usize].to_vec()
}

/// The bump allocator says where a file's bytes are on its backing file: the
/// extent of the whole file, or of a range inside it, holds exactly those
/// bytes, and a range past the end of the file has no extent.
///
/// Kills `bump_allocator.rs: replace <impl StorageBackend for BumpAllocatorBackend>::get_physical_extent -> Option<(u64, u64)> with Some((1, 0))`.
#[cfg(unix)]
#[test]
fn bump_allocator_extents_hold_the_file_bytes_on_the_device() {
    let dir = tempfile::tempdir().expect("tempdir");
    let device = dir.path().join("device.img");
    let core = bump_core(&device);
    let pid = core.register_process(1000, 1, 0, 0);
    let branch = core.branch_for_process(&pid);
    // A file before it, so the one looked at does not start the device.
    write_file(&core, &pid, "/first.bin", b"first file");
    write_file(&core, &pid, "/kernel.bin", b"0123456789abcdef");

    let whole = core
        .get_file_physical_extent(branch, Path::new("/kernel.bin"), 0, 0)
        .expect("extents of /kernel.bin");
    assert_eq!(whole.len(), 1, "one extent for the whole file: {whole:?}");
    assert_eq!(whole[0].1, 16, "the extent is as long as the file");
    assert_eq!(device_bytes(&device, whole[0]), b"0123456789abcdef");

    let middle = core
        .get_file_physical_extent(branch, Path::new("/kernel.bin"), 4, 8)
        .expect("extents of bytes 4..12 of /kernel.bin");
    assert_eq!(middle, [(whole[0].0 + 4, 8)]);
    assert_eq!(device_bytes(&device, middle[0]), b"456789ab");

    let first = core
        .get_file_physical_extent(branch, Path::new("/first.bin"), 0, 0)
        .expect("extents of /first.bin");
    assert_eq!(first.len(), 1, "one extent for /first.bin: {first:?}");
    assert_eq!(device_bytes(&device, first[0]), b"first file");

    assert!(
        core.get_file_physical_extent(branch, Path::new("/kernel.bin"), 16, 4)
            .expect("extents past the end of /kernel.bin")
            .is_empty(),
        "nothing of the file lies past its end"
    );
}

/// Growing a file past the block the bump allocator gave it moves it to a
/// larger region: what it held stays, the rest reads as zeros, and the file
/// next to it is untouched.
///
/// Kills `bump_allocator.rs: replace + with - in <impl StorageBackend for BumpAllocatorBackend>::truncate`.
#[test]
fn bump_allocator_growing_a_file_past_its_block_keeps_its_bytes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let device = dir.path().join("device.img");
    let core = bump_core(&device);
    let pid = core.register_process(1000, 1, 0, 0);
    write_file(&core, &pid, "/before.bin", b"neighbour");
    write_file(&core, &pid, "/grow.bin", b"keep");

    let len = 3 * BLOCK + 5;
    core.truncate(&pid, Path::new("/grow.bin"), len).expect("grow /grow.bin");

    let mut expected = b"keep".to_vec();
    expected.resize(len as usize, 0);
    let grown = read_file(&core, &pid, "/grow.bin");
    assert_eq!(grown.len(), expected.len(), "length of the grown file");
    assert!(
        grown == expected,
        "the grown file is its old bytes, then zeros"
    );
    assert_eq!(
        core.getattr(&pid, Path::new("/grow.bin")).expect("getattr /grow.bin").len,
        len
    );
    assert_eq!(read_file(&core, &pid, "/before.bin"), b"neighbour");
}

/// A read blockmap names the device blocks the writes were given: for the
/// whole written range and for a part of it; for a copy-on-write clone, its
/// base's blocks until it writes and its own block where it has written;
/// and no blocks for a content the allocator does not know.
///
/// Kills `device_allocator.rs: replace DeviceAllocator::resolve_extents_recursive -> Vec<(u64, u64)> with vec![(0, 1)]`.
#[test]
fn device_allocator_reads_resolve_to_the_blocks_writes_were_given() {
    let backend = DeviceAllocatorBackend::new(64 * BLOCK, BLOCK);
    let branch = BranchId::DEFAULT;
    // Another content takes the first block, so the one looked at does not
    // start the device.
    let other = backend.allocate(&[]).expect("allocate other");
    assert_eq!(
        backend.blockmap_file(branch, other, 0, BLOCK, true).expect("write other"),
        [(0, BLOCK)]
    );

    let base = backend.allocate(&[]).expect("allocate base");
    let written = backend.blockmap_file(branch, base, 0, 2 * BLOCK, true).expect("write base");
    assert_eq!(written, [(BLOCK, 2 * BLOCK)]);
    assert_eq!(
        backend.blockmap_file(branch, base, 0, 2 * BLOCK, false).expect("read base"),
        written,
        "a read of what was written names the same blocks"
    );
    assert_eq!(
        backend
            .blockmap_file(branch, base, BLOCK, BLOCK, false)
            .expect("read the second block of base"),
        [(2 * BLOCK, BLOCK)]
    );

    let clone = backend.clone_cow(base).expect("clone base");
    assert_eq!(
        backend.blockmap_file(branch, clone, 0, 2 * BLOCK, false).expect("read clone"),
        written,
        "a clone that has not written reads its base's blocks"
    );
    let own = backend
        .blockmap_file(branch, clone, BLOCK, BLOCK, true)
        .expect("write the second block of clone");
    assert_eq!(own, [(3 * BLOCK, BLOCK)]);
    assert_eq!(
        backend
            .blockmap_file(branch, clone, BLOCK, BLOCK, false)
            .expect("read the second block of clone"),
        own,
        "the clone reads the block it wrote"
    );
    assert_eq!(
        backend
            .blockmap_file(branch, clone, 0, BLOCK, false)
            .expect("read the first block of clone"),
        [(BLOCK, BLOCK)],
        "the block the clone did not write is still its base's"
    );
    assert_eq!(
        backend
            .blockmap_file(branch, base, BLOCK, BLOCK, false)
            .expect("read the second block of base again"),
        [(2 * BLOCK, BLOCK)],
        "the base keeps its own block"
    );

    assert!(
        backend
            .blockmap_file(branch, crate::types::ContentId::new(999), 0, BLOCK, false)
            .expect("read an unknown content")
            .is_empty(),
        "an unknown content has no blocks"
    );
}

/// Growing a content reserves device space for the part it adds and no
/// more: on a device with one block left, a one-block file grows to two —
/// its new block mapped right after the old one — and the device is then
/// full.
///
/// Kills `device_allocator.rs: replace - with + in <impl StorageBackend for DeviceAllocatorBackend>::truncate`.
#[test]
fn device_allocator_growing_a_file_reserves_only_what_it_adds() {
    let backend = DeviceAllocatorBackend::new(2 * BLOCK, BLOCK);
    let id = backend.allocate(&[]).expect("allocate");
    assert_eq!(
        backend.write(id, 0, &[0xA5; BLOCK as usize]).expect("write one block"),
        BLOCK as usize
    );

    backend
        .truncate(id, 2 * BLOCK)
        .expect("one free block is room to grow by one block");

    assert_eq!(backend.get_physical_extent(id), Some((0, 2 * BLOCK)));
    assert_eq!(
        backend
            .blockmap_file(BranchId::DEFAULT, id, BLOCK, BLOCK, false)
            .expect("read the added block"),
        [(BLOCK, BLOCK)]
    );
    assert!(
        backend.allocate(&[0x5A]).is_err(),
        "the grown file filled the device"
    );
}

/// A discarded branch's segments are freed: the branch has no device space
/// left to write into, while the default branch keeps its own.
///
/// Kills `device_allocator.rs: replace DeviceAllocatorBackend::discard_branch_segments with ()`.
#[test]
fn device_allocator_a_discarded_branch_has_no_segment_to_write_into() {
    let backend = DeviceAllocatorBackend::new(64 * BLOCK, BLOCK);
    let task = BranchId(42);
    backend.create_segment(task, 8 * BLOCK).expect("create the task segment");
    let id = backend.allocate(&[]).expect("allocate");
    let first = backend
        .blockmap_file(task, id, 0, BLOCK, true)
        .expect("the task writes into its segment");
    assert_eq!(first.len(), 1, "one extent for one block: {first:?}");

    backend.discard_branch_segments(task);

    assert!(
        backend.blockmap_file(task, id, BLOCK, BLOCK, true).is_err(),
        "a discarded branch has no segment to write into"
    );
    let other = backend.allocate(&[]).expect("allocate in the default branch");
    assert!(
        backend.blockmap_file(BranchId::DEFAULT, other, 0, BLOCK, true).is_ok(),
        "the default branch still writes"
    );
}
