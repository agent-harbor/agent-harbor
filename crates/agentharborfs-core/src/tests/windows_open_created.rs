// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a Windows interpose open made the object it names
//! ([`WindowsOpenTarget::created`]).
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2: a program sees what it would see
//! on the host, and an open tells it whether it found the file or made it —
//! `CreateFileW` leaves `ERROR_ALREADY_EXISTS` for a `CREATE_ALWAYS` /
//! `OPEN_ALWAYS` open of an existing file
//! (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>),
//! `NtCreateFile` reports `FILE_CREATED` or `FILE_OPENED` /
//! `FILE_OVERWRITTEN` / `FILE_SUPERSEDED`
//! (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>).
//! The daemon opens a workspace object's copy in the backstore, which the
//! resolver has made by then, so only the overlay knows; until 2026-10-06 it
//! did not say, and every forwarded open reported a found file
//! (issue `2026-10-05-replacing-a-workspace-file-reports-a-new-file`, fixed in `ec3e088bb3`).

use super::windows_links::Session;
use crate::error::FsError;
use crate::platform::{O_CREAT, O_EXCL, O_RDONLY, O_TRUNC, O_WRONLY};

/// `CREATE_ALWAYS` / `FILE_OVERWRITE_IF` / `FILE_SUPERSEDE`, as the shim
/// sends them.
const REPLACE: u32 = O_WRONLY | O_CREAT | O_TRUNC;
/// `OPEN_ALWAYS` / `FILE_OPEN_IF`.
const OPEN_OR_CREATE: u32 = O_WRONLY | O_CREAT;

#[test]
fn an_object_of_the_host_workspace_was_found_not_made() {
    let s = Session::new();
    // `tfile.txt` exists in the lower layer only: the open copies it up.
    let target = s.open(&s.ws("tfile.txt"), REPLACE).expect("replace");
    assert_eq!(target.created, Some(false));
    // Now a node of the branch.
    let target = s.open(&s.ws("tfile.txt"), OPEN_OR_CREATE).expect("open again");
    assert_eq!(target.created, Some(false));
    // A directory of the lower layer.
    let target = s.open(&s.ws("tdir"), O_RDONLY).expect("open the directory");
    assert_eq!(target.created, Some(false));
}

#[test]
fn a_missing_object_is_made_once() {
    let s = Session::new();
    for flags in [REPLACE, OPEN_OR_CREATE] {
        let name = format!("new-{flags:x}.txt");
        let target = s.open(&s.ws(&name), flags).expect("create");
        assert_eq!(target.created, Some(true), "{name}: the first open made it");
        let target = s.open(&s.ws(&name), flags).expect("open again");
        assert_eq!(target.created, Some(false), "{name}: the second found it");
    }
    // An exclusive create makes it, and then finds it taken.
    let target = s.open(&s.ws("excl.txt"), O_WRONLY | O_CREAT | O_EXCL).expect("create new");
    assert_eq!(target.created, Some(true));
    assert!(matches!(
        s.open(&s.ws("excl.txt"), O_WRONLY | O_CREAT | O_EXCL),
        Err(FsError::AlreadyExists)
    ));
}

#[test]
fn a_file_an_unhooked_call_wrote_into_the_branch_was_found() {
    let s = Session::new();
    // What an `NtCreateFile` relative to a forwarded directory handle does:
    // writes into the session upper with no node behind it.
    std::fs::write(s.bs("unhooked.txt"), "UNHOOKED").expect("write the upper directly");
    let target = s.open(&s.ws("unhooked.txt"), REPLACE).expect("replace");
    assert_eq!(target.created, Some(false));
}

#[test]
fn a_passthrough_object_is_left_to_the_daemons_own_open() {
    let s = Session::new();
    let target = s.open(&s.out.path().join("outside.txt"), O_RDONLY).expect("read");
    assert_eq!(target.created, None);
}
