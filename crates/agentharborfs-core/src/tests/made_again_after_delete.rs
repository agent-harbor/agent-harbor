// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A name the branch deleted and made again names the new object.
//!
//! Deleting a lower-layer file records a whiteout, and the Unix interpose
//! open (`FsCore::fd_open`, which serves the Linux and macOS interpose
//! daemons) lets a whiteout dominate everything else it knows of the name: a
//! whited-out name is opened as a missing one, so a plain open fails
//! `ENOENT` and only `O_CREAT` reaches it. Creating the name again clears
//! the whiteout and makes a new object (`specs/AgentHarborFS/AgentHarborFS.md`
//! § "Copy-up Triggers & Whiteouts"): from then on the name is an existing
//! file to every open, so an exclusive create of it fails `EEXIST`, as
//! `open(2)` requires of `O_CREAT | O_EXCL`
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html>).

/// The session deletes the lower file `tfile.txt` and creates it anew
/// through the interpose open: an exclusive create of the name then fails
/// as taken, and a plain open serves the new file's content.
///
/// Kills `vfs.rs: replace FsCore::clear_whiteout with ()` and
/// `vfs.rs: replace FsCore::clear_whiteout_in_branch with ()`: with the
/// whiteout left behind, the exclusive create took the name for a missing
/// one and opened the new file instead of failing.
#[cfg(unix)]
#[test]
fn an_exclusive_create_of_a_deleted_lower_file_made_again_fails() {
    use super::windows_links::Session;
    use crate::platform::{O_CREAT, O_EXCL, O_RDONLY, O_TRUNC, O_WRONLY};
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, RawFd};

    // Take ownership of a descriptor `fd_open` returned, so it is closed.
    // SAFETY: `fd_open` hands the caller a new open descriptor it owns, and
    // the test wraps each one exactly once.
    let file_of = |fd: i64| unsafe { std::fs::File::from_raw_fd(fd as RawFd) };

    let s = Session::new();
    let pid = s.pid.as_u32();
    let name = s.ws("tfile.txt"); // The lower layer's `TFILE`.
    s.core.unlink(&s.pid, &name).expect("delete the lower file");
    if let Ok(fd) = s.core.fd_open(pid, &name, O_RDONLY, 0) {
        drop(file_of(fd));
        panic!("a plain open of the deleted name succeeded");
    }

    // Made again through the interpose open: a new file, written through
    // the descriptor the create returned.
    let fd = s
        .core
        .fd_open(pid, &name, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        .expect("create the deleted name again");
    file_of(fd).write_all(b"NEW").expect("write the new file");

    // The name is taken now: an exclusive create fails, with the message
    // the interpose daemons report as `EEXIST`.
    match s.core.fd_open(pid, &name, O_WRONLY | O_CREAT | O_EXCL, 0o644) {
        Ok(fd) => {
            drop(file_of(fd));
            panic!("an exclusive create of the name made again succeeded");
        }
        Err(e) => assert!(e.contains("File exists"), "exclusive create: {e}"),
    }

    // A plain open serves the new file: not the lower one, not nothing.
    let fd = s.core.fd_open(pid, &name, O_RDONLY, 0).expect("open the name made again");
    let mut content = String::new();
    file_of(fd).read_to_string(&mut content).expect("read the new file");
    assert_eq!(content, "NEW");
}
