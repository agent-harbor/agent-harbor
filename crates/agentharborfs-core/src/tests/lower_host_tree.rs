// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host tree under an overlay ([`HostLowerFs`]): which host file a path
//! names ([`LowerFs::host_path`]), what a lookup of a name the host does not
//! have reports ([`LowerFs::lookup`]), and the lexical normalization of the
//! paths it is asked about ([`normalize_path`]).

use super::*;
use crate::overlay::{HostLowerFs, normalize_path};
use std::io::Read;
use std::path::{Path, PathBuf};

/// A lower layer over a fresh host tree holding `sub/file.txt`.
fn host_tree() -> (tempfile::TempDir, HostLowerFs) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("sub")).expect("mkdir sub");
    std::fs::write(dir.path().join("sub").join("file.txt"), b"LOWER").expect("write file.txt");
    let lower = HostLowerFs::new(dir.path().to_path_buf()).expect("lower layer");
    (dir, lower)
}

/// A host tree names a host file for each way the core spells a lower object
/// — relative to the overlay root (FUSE, WinFSP) or as the host path itself
/// (interpose), `.` and `..` included — and it is the very file `open_ro`
/// reads, as the reflink copy-up needs.
///
/// Kills `overlay.rs: replace <impl LowerFs for HostLowerFs>::host_path -> Option<PathBuf> with None`.
#[test]
fn host_path_names_the_file_open_ro_reads() {
    let (dir, lower) = host_tree();
    let file = dir.path().join("sub").join("file.txt");
    for spelled in [
        PathBuf::from("/sub/file.txt"),
        PathBuf::from("/sub/./../sub/file.txt"),
        file.clone(),
        dir.path().join("sub").join("..").join("sub").join("file.txt"),
    ] {
        let host = lower
            .host_path(&spelled)
            .unwrap_or_else(|| panic!("a host tree names a host file for {}", spelled.display()));
        assert_eq!(host, file, "host path of {}", spelled.display());
        let mut through_lower = Vec::new();
        lower
            .open_ro(&spelled)
            .unwrap_or_else(|e| panic!("open_ro {}: {e:?}", spelled.display()))
            .read_to_end(&mut through_lower)
            .expect("read through the lower layer");
        assert_eq!(
            std::fs::read(&host).expect("read the host file"),
            through_lower,
            "host_path and open_ro of {} name one file",
            spelled.display()
        );
    }
}

/// A lookup of a name the host does not have — itself missing, or below a
/// missing directory — reports `NotFound`, as [`LowerFs::lookup`] promises;
/// the names the host has are a directory and an other object.
///
/// Kills `overlay.rs: replace == with != in host_error`.
#[test]
fn lookup_of_a_name_the_host_lacks_is_not_found() {
    let (_dir, lower) = host_tree();
    for missing in ["/absent.txt", "/sub/absent.txt", "/absent/child.txt"] {
        match lower.lookup(Path::new(missing)) {
            Err(FsError::NotFound) => {}
            other => panic!("lookup of {missing}: expected NotFound, got {other:?}"),
        }
    }
    assert_eq!(
        lower.lookup(Path::new("/sub")).expect("lookup /sub"),
        LowerObject::Directory
    );
    assert_eq!(
        lower.lookup(Path::new("/sub/file.txt")).expect("lookup /sub/file.txt"),
        LowerObject::Other
    );
}

/// Lexical normalization keeps each `..` that climbs above the start of a
/// relative path — `a/../..` is `..`, the parent of where it starts, not `.`
/// — and resolves every other `..` against the name before it.
///
/// Kills `overlay.rs: replace -= with /= in normalize_path`.
#[test]
fn normalize_path_keeps_the_steps_above_a_relative_start() {
    for (path, normalized) in [
        ("a/../..", ".."),
        ("a/b/../../../c", "../c"),
        ("../x/../..", "../.."),
        ("a/./b/../..", "."),
        ("a/b/../c", "a/c"),
    ] {
        assert_eq!(
            normalize_path(Path::new(path)),
            PathBuf::from(normalized),
            "normalize_path({path})"
        );
    }
}
