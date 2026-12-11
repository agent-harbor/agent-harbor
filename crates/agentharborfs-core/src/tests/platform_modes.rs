// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `platform`'s mode predicates: what an `st_mode` says the object is
//! (POSIX.1-2017 `<sys/stat.h>`: `S_ISREG`, `S_ISDIR`, `S_ISLNK`).

use crate::platform::{S_IFDIR, S_IFLNK, S_IFREG, is_directory, is_regular, is_symlink};

/// A symbolic link's mode says it is a symbolic link, and nothing else's
/// does.
///
/// Kills `platform.rs: replace is_symlink -> bool with false`.
#[test]
fn a_symlink_mode_is_a_symlink_and_nothing_else() {
    let link = S_IFLNK | 0o777;
    assert!(is_symlink(link));
    assert!(!is_regular(link));
    assert!(!is_directory(link));
    assert!(!is_symlink(S_IFREG | 0o644));
    assert!(!is_symlink(S_IFDIR | 0o755));
}
