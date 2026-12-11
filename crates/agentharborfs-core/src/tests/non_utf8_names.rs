// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Names that are not UTF-8, made and looked up through the by-id entry
//! points (`FsCore::create_child_by_id`, `resolve_child_id_by_id_name`,
//! `getattr_child_by_id_name`), which an adapter uses to reproduce a name's
//! bytes exactly.
//!
//! A POSIX file name is a string of bytes, any but `/` and NUL (Base
//! Definitions, chapter 3, "Filename":
//! <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap03.html>):
//! two names that differ in one byte are two directory entries, each found
//! by its own bytes only, and a listing (`FsCore::readdir_plus_raw`) gives
//! each back as it was made.

use super::*;
use std::path::Path;

/// Three names that are not UTF-8 and differ from each other in one byte
/// each are three entries of one directory: each is made, found by its own
/// bytes and listed with them; a fourth, never made, is not found.
///
/// Kills `vfs.rs: replace FsCore::percent_encode_name -> String with
/// String::new()`: every name that is not UTF-8 got the same internal name,
/// so the second one made failed as taken.
#[test]
fn names_that_are_not_utf8_and_differ_in_one_byte_are_distinct_entries() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let dir_path = Path::new("/raw");
    core.mkdir(&pid, dir_path, 0o755).expect("mkdir");
    let branch = core.branch_for_process(&pid);
    let (dir, _) = core.resolve_path_public(&pid, dir_path).expect("resolve the directory");

    let names: [&[u8]; 3] = [b"fo\x80o", b"fo\x81o", b"\xff"];
    let ids: Vec<u64> = names
        .iter()
        .map(|name| {
            core.create_child_by_id(branch, dir, name, 0, 0o644)
                .unwrap_or_else(|e| panic!("create {name:?}: {e:?}"))
        })
        .collect();

    for (name, id) in names.iter().zip(&ids) {
        assert_eq!(
            core.resolve_child_id_by_id_name(branch, dir, name).expect("resolve"),
            *id,
            "{name:?} names the entry made with it"
        );
        assert!(
            core.getattr_child_by_id_name(branch, dir, name).is_ok(),
            "getattr {name:?}"
        );
    }
    let never_made: &[u8] = b"fo\x82o";
    assert!(matches!(
        core.resolve_child_id_by_id_name(branch, dir, never_made),
        Err(FsError::NotFound)
    ));
    assert!(matches!(
        core.getattr_child_by_id_name(branch, dir, never_made),
        Err(FsError::NotFound)
    ));

    let mut listed: Vec<Vec<u8>> = core
        .readdir_plus_raw(&pid, dir_path)
        .expect("list")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    listed.sort();
    let mut expected: Vec<Vec<u8>> = names.iter().map(|name| name.to_vec()).collect();
    expected.sort();
    assert_eq!(listed, expected);
}
