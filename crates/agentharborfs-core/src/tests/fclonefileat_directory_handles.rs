// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`FsCore::fclonefileat`] (`macOS-FS-Hooks.md`) clones the file
//! `src_path` names, relative to the directory the handle `src_dirfd` is
//! open on, to `dst_path`, relative to the directory `dst_dirfd` is open
//! on: the directory-relative form of the macOS `clonefile(2)` man page
//! (`clonefileat`), where a descriptor that is not open on a directory is
//! `ENOTDIR` ([`FsError::NotADirectory`]). The handles below are open on the
//! root, so the names mean the same whether the core resolves them against
//! the handles' directories or against the root.

use super::*;
use std::path::Path;

/// The bytes of the file at `path`, read through a fresh handle.
fn content(core: &FsCore, pid: &PID, path: &str) -> Vec<u8> {
    let handle = core.open(pid, Path::new(path), &super::ro()).expect("open for reading");
    let mut buf = vec![0u8; 64];
    let read = core.read(pid, handle, 0, &mut buf).expect("read");
    core.close(pid, handle).expect("close");
    buf.truncate(read);
    buf
}

/// A clone made through two directory handles holds the source's bytes,
/// and the source keeps them; a file handle in either directory position is
/// refused, and nothing is made.
///
/// Kills `vfs.rs: replace match guard matches!(handle.kind,
/// HandleType::Directory { .. }) with false in FsCore::fclonefileat` (every
/// source directory handle refused).
#[test]
fn fclonefileat_clones_through_directory_handles_and_refuses_file_handles() {
    let core = super::test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let handle = core
        .create(&pid, Path::new("/src.txt"), &super::rw_create())
        .expect("create the source");
    core.write(&pid, handle, 0, b"cloned bytes").expect("write the source");
    core.close(&pid, handle).expect("close the source");
    let root = core.opendir(&pid, Path::new("/")).expect("opendir /");

    core.fclonefileat(
        &pid,
        root,
        Path::new("src.txt"),
        root,
        Path::new("clone.txt"),
        0,
    )
    .expect("fclonefileat through directory handles");
    assert_eq!(content(&core, &pid, "/clone.txt"), b"cloned bytes");
    assert_eq!(content(&core, &pid, "/src.txt"), b"cloned bytes");

    let file = core.open(&pid, Path::new("/src.txt"), &super::ro()).expect("open the source");
    for (src_dir, dst_dir, dst) in [(file, root, "from_file.txt"), (root, file, "into_file.txt")] {
        let refused = core.fclonefileat(
            &pid,
            src_dir,
            Path::new("src.txt"),
            dst_dir,
            Path::new(dst),
            0,
        );
        assert!(
            matches!(refused, Err(FsError::NotADirectory)),
            "a file handle as a directory is refused: {refused:?}"
        );
        assert!(
            matches!(
                core.getattr(&pid, Path::new(&format!("/{dst}"))),
                Err(FsError::NotFound)
            ),
            "a refused clone makes nothing"
        );
    }
    core.close(&pid, file).expect("close the source");
    core.close(&pid, root).expect("close /");
}
