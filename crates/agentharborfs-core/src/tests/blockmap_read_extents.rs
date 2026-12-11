// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSKit's `blockmapFile` hands the kernel the device extents of a file so
//! that the kernel does the I/O on the device itself
//! (`FSVolume.KernelOffloadedIOOperations`,
//! <https://developer.apple.com/documentation/fskit/fsvolume/kerneloffloadediooperations>).
//! For a read, [`FsCore::blockmap_file`] reports where the requested bytes
//! of the file lie on the backing device: from the requested offset to the
//! end of the requested range or of the file, whichever comes first, and
//! nothing for a range that starts at or past the end of the file. On a
//! bump-allocator store ([`crate::bump_allocator::BumpAllocatorBackend`]) a
//! file's bytes lie in one extent of the device file, so the test reads the
//! device file at each reported extent and finds the file's bytes there.

use super::*;
use std::path::Path;

/// Make `path` holding `content`, flushed to the device.
fn write_file(core: &FsCore, pid: &PID, path: &str, content: &[u8]) {
    let handle = core.create(pid, Path::new(path), &super::rw_create()).expect("create the file");
    core.write(pid, handle, 0, content).expect("write the file");
    core.fsync(pid, handle, false).expect("flush the file to the device");
    core.close(pid, handle).expect("close the file");
}

/// The extents a read blockmap reports for `[offset, offset + length)` of a
/// 100-byte file (`length` 0: to its end) are its bytes on the device, cut
/// at the end of the file.
///
/// Kills `vfs.rs: replace - with / in FsCore::blockmap_file` (the bytes
/// left from the offset computed as a quotient: a panic at offset 0, a
/// wrong length elsewhere).
#[test]
fn a_read_blockmap_reports_where_the_requested_bytes_lie_on_the_device() {
    let temp = tempfile::tempdir().expect("tempdir");
    let device = temp.path().join("device");
    std::fs::File::create(&device)
        .and_then(|file| file.set_len(1 << 20))
        .expect("make the device file");
    let mut core = super::test_core();
    core.set_backstore_bump_allocator(&device, 4096).expect("bump-allocator store");
    let pid = core.register_process(1000, 1000, 0, 0);
    let branch = core.branch_for_pid(&pid);
    // A file allocated first, so the one under test does not start at
    // device offset 0.
    write_file(&core, &pid, "/before.bin", &[0xEE; 10]);
    let content: Vec<u8> = (1..=100u8).collect();
    write_file(&core, &pid, "/data.bin", &content);
    let path = Path::new("/data.bin");
    let on_device = std::fs::read(&device).expect("read the device file");
    let device_bytes =
        |(start, len): (u64, u64)| &on_device[start as usize..(start + len) as usize];

    let whole = core.blockmap_file(branch, path, 0, 0, false).expect("blockmap the whole file");
    assert_eq!(whole.len(), 1, "one extent holds the file: {whole:?}");
    let (start, len) = whole[0];
    assert_eq!(len, 100, "the whole file is mapped");
    assert_eq!(
        device_bytes(whole[0]),
        &content[..],
        "the file's bytes are at the extent"
    );

    // (offset, length, bytes mapped): to the end of the file, or of the
    // range when that ends first; never past the end of the file.
    for (offset, length, mapped) in [(10, 0, 90), (10, 20, 20), (10, 1000, 90), (60, 0, 40)] {
        let extents = core
            .blockmap_file(branch, path, offset, length, false)
            .expect("blockmap a range");
        assert_eq!(
            extents,
            vec![(start + offset, mapped)],
            "offset {offset}, length {length}"
        );
        let from = offset as usize;
        assert_eq!(
            device_bytes(extents[0]),
            &content[from..from + mapped as usize],
            "offset {offset}, length {length}: the requested bytes are at the extent"
        );
    }

    for offset in [100, 150] {
        let extents = core
            .blockmap_file(branch, path, offset, 10, false)
            .expect("blockmap past the end");
        assert!(
            extents.is_empty(),
            "offset {offset}: nothing past the end: {extents:?}"
        );
    }
}
