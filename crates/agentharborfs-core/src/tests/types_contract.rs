// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Conversions `types` promises at its edges: the Windows rename flags a
//! `RenameReplace` is decoded from, the link kinds the control plane sends
//! by wire code, and the `MetadataOnlyFd` wrappers of `ftruncate(2)` and
//! `fsync(2)`, which report what the kernel reports.

use crate::types::{LinkKind, RenameReplace};
use agentharborfs_proto::messages::WindowsRename as W;

/// `RenameReplace::windows` decodes each `FILE_RENAME_*` flag on its own:
/// a flag the caller set is on, one it did not set is off.
///
/// Kills `types.rs: replace != with == in RenameReplace::windows` (the
/// `POSIX_SEMANTICS` test).
#[test]
fn windows_rename_flags_decode_independently() {
    let decoded = |flags| match RenameReplace::windows(flags) {
        RenameReplace::Windows {
            replace_if_exists,
            posix_semantics,
            ignore_readonly_attribute,
        } => (
            replace_if_exists,
            posix_semantics,
            ignore_readonly_attribute,
        ),
        RenameReplace::Posix => panic!("a Windows rename decodes as a Windows rename"),
    };
    assert_eq!(decoded(0), (false, false, false));
    assert_eq!(decoded(W::REPLACE_IF_EXISTS), (true, false, false));
    assert_eq!(decoded(W::POSIX_SEMANTICS), (false, true, false));
    assert_eq!(decoded(W::IGNORE_READONLY_ATTRIBUTE), (false, false, true));
    assert_eq!(
        decoded(W::REPLACE_IF_EXISTS | W::POSIX_SEMANTICS | W::IGNORE_READONLY_ATTRIBUTE),
        (true, true, true)
    );
}

/// Every link kind survives the control plane: the kind a wire code names
/// is the kind that sent it, and a code that names no kind decodes to
/// `None` ("`None` for a code that names none").
///
/// Kills `types.rs: replace LinkKind::from_wire_code -> Option<Self> with
/// None` and `... with Some(Default::default())`.
#[test]
fn link_kinds_round_trip_through_their_wire_codes() {
    for kind in [
        LinkKind::Symlink,
        LinkKind::DirectorySymlink,
        LinkKind::Junction,
    ] {
        assert_eq!(LinkKind::from_wire_code(kind.wire_code()), Some(kind));
    }
    assert_eq!(LinkKind::from_wire_code(0), None);
    assert_eq!(LinkKind::from_wire_code(u8::MAX), None);
}

#[cfg(unix)]
mod metadata_only_fd {
    use crate::types::MetadataOnlyFd;
    use std::os::fd::IntoRawFd;

    /// A `MetadataOnlyFd` owning a fresh read-write temporary file.
    fn temp_fd() -> (tempfile::NamedTempFile, MetadataOnlyFd) {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        let fd = file.reopen().expect("reopen temp file").into_raw_fd();
        (file, MetadataOnlyFd::from_raw_fd(fd))
    }

    /// A successful `ftruncate(2)` is reported as success, and the file
    /// has the new length.
    ///
    /// Kills `types.rs: replace < with <= in MetadataOnlyFd::ftruncate`.
    #[test]
    fn ftruncate_reports_success_and_sets_the_length() {
        let (file, fd) = temp_fd();
        fd.ftruncate(4096).expect("ftruncate of an open file succeeds");
        assert_eq!(fd.fstat().expect("fstat").st_size, 4096);
        assert_eq!(
            std::fs::metadata(file.path()).expect("metadata").len(),
            4096
        );
    }

    /// A successful `fsync(2)` is reported as success.
    ///
    /// Kills `types.rs: replace < with == in MetadataOnlyFd::fsync`.
    #[test]
    fn fsync_reports_success() {
        let (_file, fd) = temp_fd();
        fd.fsync().expect("fsync of an open file succeeds");
    }

    /// `futimens(2)` sets the times it is given, and a time the kernel
    /// refuses (a nanosecond field out of range that is neither `UTIME_NOW`
    /// nor `UTIME_OMIT`: `EINVAL`) comes back as that error, not as success.
    ///
    /// Kills `types.rs: replace < with > in MetadataOnlyFd::futimens`.
    #[test]
    fn futimens_sets_times_and_reports_a_refused_time() {
        let (_file, fd) = temp_fd();
        let at = |sec| libc::timespec {
            tv_sec: sec,
            tv_nsec: 0,
        };
        fd.futimens(&[at(1_000_000), at(2_000_000)]).expect("valid times are set");
        let st = fd.fstat().expect("fstat");
        assert_eq!((st.st_atime, st.st_mtime), (1_000_000, 2_000_000));

        let invalid = libc::timespec {
            tv_sec: 0,
            tv_nsec: 2_000_000_000,
        };
        let err = fd
            .futimens(&[invalid, invalid])
            .expect_err("an out-of-range tv_nsec is refused");
        assert_eq!(err.raw_os_error(), Some(libc::EINVAL));
    }
}
