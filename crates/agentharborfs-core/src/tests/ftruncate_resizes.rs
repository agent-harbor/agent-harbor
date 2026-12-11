// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ftruncate(2)` sets the size of the file a descriptor is open on: a
//! shorter length drops the bytes past it, a longer one extends the file,
//! and the extension reads as zero bytes
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/ftruncate.html>).

use super::*;
use std::path::Path;

/// The file's size and bytes as `getattr` and a read through `handle` see
/// them.
fn size_and_bytes(core: &FsCore, pid: &PID, handle: HandleId, path: &Path) -> (u64, Vec<u8>) {
    let len = core.getattr(pid, path).expect("getattr").len;
    let mut buf = vec![0xFFu8; 32];
    let read = core.read(pid, handle, 0, &mut buf).expect("read");
    buf.truncate(read);
    (len, buf)
}

/// A file grows to a longer length with zero bytes, keeps its size at the
/// same length, and loses its tail at a shorter one.
///
/// Kills `vfs.rs: replace > with == in FsCore::ftruncate` (a longer length
/// left the file as it was).
#[test]
fn ftruncate_extends_a_file_with_zero_bytes_and_shortens_it() {
    let core = super::test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let path = Path::new("/resized.bin");
    let handle = core.create(&pid, path, &super::rw_create()).expect("create");
    core.write(&pid, handle, 0, b"abc").expect("write");

    core.ftruncate(&pid, handle, 8).expect("ftruncate to a longer length");
    assert_eq!(
        size_and_bytes(&core, &pid, handle, path),
        (8, b"abc\0\0\0\0\0".to_vec()),
        "extended with zero bytes"
    );

    core.ftruncate(&pid, handle, 8).expect("ftruncate to the same length");
    assert_eq!(
        size_and_bytes(&core, &pid, handle, path),
        (8, b"abc\0\0\0\0\0".to_vec()),
        "the same length changes nothing"
    );

    core.ftruncate(&pid, handle, 2).expect("ftruncate to a shorter length");
    assert_eq!(
        size_and_bytes(&core, &pid, handle, path),
        (2, b"ab".to_vec()),
        "shortened"
    );
    core.close(&pid, handle).expect("close");
}
