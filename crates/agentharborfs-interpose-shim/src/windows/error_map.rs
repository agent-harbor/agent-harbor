// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Maps POSIX errno values (from the daemon protocol) to Win32 error codes
//! and NTSTATUS values.
//!
//! Two error spaces matter on Windows:
//!
//! * **Win32 errors** (returned indirectly via `SetLastError` after a Win32
//!   API returns `INVALID_HANDLE_VALUE` or `FALSE`). Used by the kernel32
//!   hooks (`CreateFileW`, `MoveFileExW`, …).
//! * **NTSTATUS** (returned directly as the function result of every `Nt*`
//!   entry point in `ntdll`). Used by the NT-API hooks (`NtCreateFile`,
//!   `NtOpenFile`, …).
//!
//! Both ultimately derive from the same daemon-reported POSIX errno, so we
//! map errno → Win32 in `posix_errno_to_win32` and errno → NTSTATUS in
//! `posix_errno_to_ntstatus`.  Daemon-unreachable / transport-failure
//! callers receive `ERROR_GEN_FAILURE` and `STATUS_INTERNAL_ERROR`
//! respectively.

use agentharborfs_proto::{DELETE_PENDING_ERRNO, PATH_NOT_FOUND_ERRNO};

/// Win32 `ERROR_GEN_FAILURE` — used by the shim when the daemon is unreachable
/// or returns a non-decodable error. Per `AgentHarborFS.md`:127-134 and
/// `Windows-FS-Hooks.md` "No Fallback to Real Syscalls", the shim must fail
/// the operation rather than pass it through to the host filesystem.
pub const ERROR_GEN_FAILURE: u32 = 31;

/// Convert a POSIX errno value to a Win32 error code.
///
/// The AgentHarborFS daemon protocol uses POSIX errno values on all platforms.
/// This function translates them to Win32 error codes for `SetLastError`.
///
/// # Every errno the daemon can emit must appear here
///
/// The arms below are kept in one-to-one correspondence with
/// `agentharborfs-daemon`'s `fs_error_to_errno`, which is the only producer of
/// the codes this function consumes.  `error_map_covers_every_daemon_errno`
/// pins that correspondence.
///
/// # Prefer codes the consumer actually recognises
///
/// Git-for-Windows' `err_win_to_posix`
/// (<https://github.com/git/git/blob/master/compat/mingw.c>) starts from
/// `int error = ENOSYS` and returns that for **any Win32 code it has no case
/// for** — it does not fall back to something neutral.  So picking a
/// technically-correct-but-obscure code makes every such failure print as
/// "Function not implemented".  Codes to avoid for that reason:
///
/// * `ERROR_INVALID_FUNCTION` (1) — the old catch-all here; git maps it to
///   `ENOSYS` explicitly.
/// * `ERROR_INTERNAL_ERROR` (1359) — what `EIO` used to map to; absent from
///   git's table, so it also rendered as `ENOSYS`.  `ERROR_IO_DEVICE` (1117)
///   is listed and means the same thing, so `EIO` uses that instead.
///
/// That combination cost a full root-cause investigation once already: the
/// daemon reported an ordinary resource failure for
/// `.git/objects/pack`, it degraded to `EIO`, and git printed
/// `unable to open object pack directory: .git/objects/pack: Function not
/// implemented` — sending the reader hunting for an unimplemented hook.
/// Same family as the `ERROR_GEN_FAILURE` masking trap documented on
/// [`ERROR_GEN_FAILURE`].
#[allow(dead_code)]
pub fn posix_errno_to_win32(errno: u32) -> u32 {
    match errno {
        1 => 5, // EPERM -> ERROR_ACCESS_DENIED
        2 => 2, // ENOENT -> ERROR_FILE_NOT_FOUND
        // A component before the last is missing or is not a directory:
        // ERROR_PATH_NOT_FOUND, as the host reports it
        // (`agentharborfs_proto::PATH_NOT_FOUND_ERRNO`).
        PATH_NOT_FOUND_ERRNO => 3,
        // The object has a delete pending: STATUS_DELETE_PENDING, which
        // Win32 reports as ERROR_ACCESS_DENIED
        // (`agentharborfs_proto::DELETE_PENDING_ERRNO`).
        DELETE_PENDING_ERRNO => 5,
        5 => 1117,  // EIO -> ERROR_IO_DEVICE (see the note below on 1359)
        9 => 6,     // EBADF -> ERROR_INVALID_HANDLE
        13 => 5,    // EACCES -> ERROR_ACCESS_DENIED
        16 => 170,  // EBUSY -> ERROR_BUSY
        17 => 183,  // EEXIST -> ERROR_ALREADY_EXISTS
        18 => 17,   // EXDEV -> ERROR_NOT_SAME_DEVICE
        20 => 267,  // ENOTDIR -> ERROR_DIRECTORY
        21 => 5,    // EISDIR -> ERROR_ACCESS_DENIED
        22 => 87,   // EINVAL -> ERROR_INVALID_PARAMETER
        24 => 4,    // EMFILE -> ERROR_TOO_MANY_OPEN_FILES
        28 => 112,  // ENOSPC -> ERROR_DISK_FULL
        30 => 19,   // EROFS -> ERROR_WRITE_PROTECT
        36 => 206,  // ENAMETOOLONG -> ERROR_FILENAME_EXCED_RANGE
        38 => 120,  // ENOSYS -> ERROR_CALL_NOT_IMPLEMENTED
        39 => 145,  // ENOTEMPTY -> ERROR_DIR_NOT_EMPTY
        40 => 1921, // ELOOP -> ERROR_CANT_RESOLVE_FILENAME
        // EREMOTE -> ERROR_NOT_SUPPORTED.  This is the interpose
        // `FORWARDING_UNAVAILABLE` decline (see
        // `agentharborfs_proto::FORWARDING_UNAVAILABLE_ERRNO`).  It only
        // reaches an application when the per-file KBP fallback is
        // unavailable, i.e. when there is no verifiably-live device map
        // to route the retry through — see `super::kbp_fallback`.  Map it
        // to a specific, diagnosable code rather than letting it fall
        // into ERROR_GEN_FAILURE, which is the masked-errno trap that has
        // cost this project several misdiagnoses.
        66 => 50,
        95 => 50, // ENOTSUP -> ERROR_NOT_SUPPORTED
        // Unknown errno: a generic failure, NOT a claim about implementedness.
        _ => ERROR_GEN_FAILURE,
    }
}

// ─── NTSTATUS constants ─────────────────────────────────────────────────────
//
// NTSTATUS values are 32-bit integers; the top two bits encode the severity
// (00=success, 01=informational, 10=warning, 11=error). The standard error
// codes below are taken from `ntstatus.h`.

#[allow(dead_code)]
pub const STATUS_SUCCESS: i32 = 0x0000_0000_u32 as i32;
#[allow(dead_code)]
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001_u32 as i32;
#[allow(dead_code)]
pub const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002_u32 as i32;
#[allow(dead_code)]
pub const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BB_u32 as i32;
#[allow(dead_code)]
pub const STATUS_TOO_MANY_OPENED_FILES: i32 = 0xC000_011F_u32 as i32;
#[allow(dead_code)]
pub const STATUS_INVALID_HANDLE: i32 = 0xC000_0008_u32 as i32;
#[allow(dead_code)]
pub const STATUS_INVALID_PARAMETER: i32 = 0xC000_000D_u32 as i32;
#[allow(dead_code)]
pub const STATUS_NO_SUCH_FILE: i32 = 0xC000_000F_u32 as i32;
#[allow(dead_code)]
pub const STATUS_ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;
#[allow(dead_code)]
pub const STATUS_OBJECT_NAME_INVALID: i32 = 0xC000_0033_u32 as i32;
#[allow(dead_code)]
pub const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
#[allow(dead_code)]
pub const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035_u32 as i32;
#[allow(dead_code)]
pub const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003A_u32 as i32;
#[allow(dead_code)]
pub const STATUS_SHARING_VIOLATION: i32 = 0xC000_0043_u32 as i32;
/// An open of a file or directory with a delete pending
/// (<https://learn.microsoft.com/openspecs/windows_protocols/ms-erref/596a1078-e883-4972-9bbc-49e60bebca55>).
pub const STATUS_DELETE_PENDING: i32 = 0xC000_0056_u32 as i32;
#[allow(dead_code)]
pub const STATUS_DISK_FULL: i32 = 0xC000_007F_u32 as i32;
#[allow(dead_code)]
pub const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BA_u32 as i32;
#[allow(dead_code)]
pub const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103_u32 as i32;
#[allow(dead_code)]
pub const STATUS_DIRECTORY_NOT_EMPTY: i32 = 0xC000_0101_u32 as i32;
#[allow(dead_code)]
pub const STATUS_NAME_TOO_LONG: i32 = 0xC000_0106_u32 as i32;
#[allow(dead_code)]
pub const STATUS_NO_MORE_FILES: i32 = 0x8000_0006_u32 as i32;
#[allow(dead_code)]
pub const STATUS_INTERNAL_ERROR: i32 = 0xC000_00E5_u32 as i32;
#[allow(dead_code)]
pub const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2_u32 as i32;
/// Warning-severity NTSTATUS used by `NtQueryDirectoryFile` when the
/// supplied output buffer is too small to hold even one entry of the
/// requested `FILE_INFORMATION_CLASS` layout.  The kernel writes a
/// partial header (when the buffer can hold at least the fixed-size
/// portion) and returns this code; the I/O Status Block's
/// `Information` field carries the number of bytes that WERE written.
#[allow(dead_code)]
pub const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
/// Error-severity NTSTATUS returned by `NtQueryDirectoryFile` (and
/// other NT-API entry points) when the caller asks for a
/// `FILE_INFORMATION_CLASS` value the implementation doesn't support.
/// The M3.7 shim returns this for classes outside the implemented
/// set (FileDirectoryInformation, FileFullDirectoryInformation,
/// FileBothDirectoryInformation, FileIdBothDirectoryInformation,
/// FileNamesInformation).
#[allow(dead_code)]
pub const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
/// `STATUS_INVALID_DEVICE_REQUEST`: what WinFsp answers for a class or a
/// device control its file system does not implement.
pub const STATUS_INVALID_DEVICE_REQUEST: i32 = 0xC000_0010_u32 as i32;

/// NTSTATUS the shim returns when the daemon is unreachable or the response
/// shape is unexpected. Maps to a generic "internal error" on the NT side,
/// which is the closest equivalent of the Win32 `ERROR_GEN_FAILURE` arm.
#[allow(dead_code)]
pub const STATUS_DAEMON_UNREACHABLE: i32 = STATUS_INTERNAL_ERROR;

/// Convert a POSIX errno value (as reported by the daemon's `Response::Error`)
/// to an NTSTATUS value suitable for returning directly from an NT-API hook.
#[allow(dead_code)]
pub fn posix_errno_to_ntstatus(errno: u32) -> i32 {
    match errno {
        1 => STATUS_ACCESS_DENIED, // EPERM
        2 => STATUS_OBJECT_NAME_NOT_FOUND,
        // See the Win32 twin above.
        PATH_NOT_FOUND_ERRNO => STATUS_OBJECT_PATH_NOT_FOUND,
        DELETE_PENDING_ERRNO => STATUS_DELETE_PENDING,
        5 => STATUS_INTERNAL_ERROR,
        9 => STATUS_INVALID_HANDLE,
        13 => STATUS_ACCESS_DENIED,
        16 => STATUS_SHARING_VIOLATION, // EBUSY — closest NT analog
        17 => STATUS_OBJECT_NAME_COLLISION,
        18 => STATUS_ACCESS_DENIED, // EXDEV — closest NT analog
        20 => STATUS_NOT_A_DIRECTORY,
        21 => STATUS_FILE_IS_A_DIRECTORY,
        22 => STATUS_INVALID_PARAMETER,
        24 => STATUS_TOO_MANY_OPENED_FILES, // EMFILE
        28 => STATUS_DISK_FULL,
        30 => STATUS_MEDIA_WRITE_PROTECTED,
        36 => STATUS_NAME_TOO_LONG,
        38 => STATUS_NOT_IMPLEMENTED, // ENOSYS
        39 => STATUS_DIRECTORY_NOT_EMPTY,
        40 => STATUS_OBJECT_NAME_INVALID,
        // EREMOTE — the interpose `FORWARDING_UNAVAILABLE` decline; see
        // the Win32 twin above for why it gets an explicit arm.
        66 => STATUS_NOT_SUPPORTED,
        95 => STATUS_NOT_SUPPORTED, // ENOTSUP
        _ => STATUS_UNSUCCESSFUL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntstatus_constants_have_error_severity() {
        // NT error codes have the top two bits set (0xC...).  This catches
        // any future copy-paste error that puts a Win32 error code (which
        // has the top bits clear) into the NTSTATUS table.
        for code in [
            STATUS_UNSUCCESSFUL,
            STATUS_INVALID_HANDLE,
            STATUS_INVALID_PARAMETER,
            STATUS_ACCESS_DENIED,
            STATUS_OBJECT_NAME_NOT_FOUND,
            STATUS_OBJECT_NAME_COLLISION,
            STATUS_FILE_IS_A_DIRECTORY,
            STATUS_NOT_A_DIRECTORY,
            STATUS_DIRECTORY_NOT_EMPTY,
            STATUS_DISK_FULL,
            STATUS_INTERNAL_ERROR,
            STATUS_MEDIA_WRITE_PROTECTED,
            STATUS_NAME_TOO_LONG,
            STATUS_OBJECT_NAME_INVALID,
        ] {
            assert_eq!(
                (code as u32) & 0xC000_0000,
                0xC000_0000,
                "expected error-severity NTSTATUS, got: 0x{:08x}",
                code as u32
            );
        }
    }

    #[test]
    fn posix_errno_to_ntstatus_covers_common_errors() {
        assert_eq!(posix_errno_to_ntstatus(2), STATUS_OBJECT_NAME_NOT_FOUND); // ENOENT
        assert_eq!(posix_errno_to_ntstatus(13), STATUS_ACCESS_DENIED); // EACCES
        assert_eq!(posix_errno_to_ntstatus(17), STATUS_OBJECT_NAME_COLLISION); // EEXIST
        assert_eq!(posix_errno_to_ntstatus(20), STATUS_NOT_A_DIRECTORY); // ENOTDIR
        assert_eq!(posix_errno_to_ntstatus(21), STATUS_FILE_IS_A_DIRECTORY); // EISDIR
        assert_eq!(posix_errno_to_ntstatus(22), STATUS_INVALID_PARAMETER); // EINVAL
        assert_eq!(posix_errno_to_ntstatus(28), STATUS_DISK_FULL); // ENOSPC
        assert_eq!(posix_errno_to_ntstatus(30), STATUS_MEDIA_WRITE_PROTECTED); // EROFS
        assert_eq!(posix_errno_to_ntstatus(39), STATUS_DIRECTORY_NOT_EMPTY); // ENOTEMPTY
    }

    #[test]
    fn posix_errno_to_ntstatus_unknown_errno_returns_unsuccessful() {
        // Unknown errno values must fall through to a generic error, never
        // accidentally return STATUS_SUCCESS (which would silently bypass
        // the daemon's refusal).
        assert_eq!(posix_errno_to_ntstatus(9999), STATUS_UNSUCCESSFUL);
        assert_ne!(posix_errno_to_ntstatus(9999), STATUS_SUCCESS);
    }

    /// Fix-3 (2026-05-27): the "file not found in overlay" path MUST map
    /// to a caller-meaningful "no such file" NTSTATUS, not the misleading
    /// STATUS_INTERNAL_ERROR (0xC00000E5) used by the daemon-unreachable
    /// arm.  Bench shell probes like `[ -f koch.nim ]` rely on the
    /// distinction: STATUS_OBJECT_NAME_NOT_FOUND lets the test expression
    /// evaluate to false (no koch.nim), while STATUS_INTERNAL_ERROR is
    /// interpreted as an actual system fault and surfaces as a FATAL
    /// terminating the build script.
    #[test]
    fn posix_enoent_maps_to_object_name_not_found_not_internal_error() {
        let mapped = posix_errno_to_ntstatus(2);
        assert_eq!(
            mapped, STATUS_OBJECT_NAME_NOT_FOUND,
            "ENOENT (POSIX 2) must map to STATUS_OBJECT_NAME_NOT_FOUND \
             (0xC0000034), not STATUS_INTERNAL_ERROR (0xC00000E5). \
             A `[ -f workspace_file ]` shell probe in a sandboxed child \
             relies on this so a genuine 'no such file' answer flows back \
             cleanly through bash's test builtin."
        );
        assert_ne!(
            mapped, STATUS_INTERNAL_ERROR,
            "ENOENT must never alias STATUS_INTERNAL_ERROR — the latter \
             is reserved for `STATUS_DAEMON_UNREACHABLE` (transport \
             failure) and conflating the two makes 'file not found' \
             debug as if the daemon were down."
        );
    }

    /// Every errno `agentharborfs-daemon::fs_error_to_errno` can emit must
    /// have an explicit, correct arm in BOTH maps.
    ///
    /// Regression guard for the bench-nim `koch-tools` preseed failure: EMFILE
    /// (from `FsError::TooManyOpenFiles`) had no arm, so it fell through the
    /// old `_ => 1` catch-all to `ERROR_INVALID_FUNCTION`.  Git-for-Windows
    /// maps that to `ENOSYS`, so the user-visible error was
    /// `unable to open object pack directory: .git/objects/pack: Function not
    /// implemented` — a claim that some hook was missing, when the daemon had
    /// actually reported a perfectly ordinary resource error.  A mislabelled
    /// errno costs far more debugging time than a missing feature.
    ///
    /// The expectations are spelled out rather than derived so that a wrong
    /// arm fails as loudly as a missing one.  Mirrors `fs_error_to_errno` in
    /// crates/agentharborfs-daemon/src/daemon.rs (the `#[cfg(not(unix))]`
    /// arm, which is the one Windows builds use) — keep the two in sync.
    #[test]
    fn error_map_covers_every_daemon_errno() {
        struct Case {
            errno: u32,
            label: &'static str,
            win32: u32,
            ntstatus: i32,
        }
        let cases = [
            Case {
                errno: 1,
                label: "EPERM (OperationNotPermitted)",
                win32: 5,
                ntstatus: STATUS_ACCESS_DENIED,
            },
            Case {
                errno: 2,
                label: "ENOENT (NotFound)",
                win32: 2,
                ntstatus: STATUS_OBJECT_NAME_NOT_FOUND,
            },
            Case {
                errno: PATH_NOT_FOUND_ERRNO,
                label: "PATH_NOT_FOUND_ERRNO (a missing directory on the way)",
                win32: 3,
                ntstatus: STATUS_OBJECT_PATH_NOT_FOUND,
            },
            Case {
                errno: DELETE_PENDING_ERRNO,
                label: "DELETE_PENDING_ERRNO (an object with a delete pending)",
                win32: 5,
                ntstatus: STATUS_DELETE_PENDING,
            },
            Case {
                errno: 5,
                label: "EIO (Io)",
                win32: 1117,
                ntstatus: STATUS_INTERNAL_ERROR,
            },
            Case {
                errno: 9,
                label: "EBADF (BadFileDescriptor)",
                win32: 6,
                ntstatus: STATUS_INVALID_HANDLE,
            },
            Case {
                errno: 13,
                label: "EACCES (AccessDenied)",
                win32: 5,
                ntstatus: STATUS_ACCESS_DENIED,
            },
            Case {
                errno: 16,
                label: "EBUSY (Busy)",
                win32: 170,
                ntstatus: STATUS_SHARING_VIOLATION,
            },
            Case {
                errno: 17,
                label: "EEXIST (AlreadyExists)",
                win32: 183,
                ntstatus: STATUS_OBJECT_NAME_COLLISION,
            },
            Case {
                errno: 18,
                label: "EXDEV (CrossDeviceLink)",
                win32: 17,
                ntstatus: STATUS_ACCESS_DENIED,
            },
            Case {
                errno: 20,
                label: "ENOTDIR (NotADirectory)",
                win32: 267,
                ntstatus: STATUS_NOT_A_DIRECTORY,
            },
            Case {
                errno: 21,
                label: "EISDIR (IsADirectory)",
                win32: 5,
                ntstatus: STATUS_FILE_IS_A_DIRECTORY,
            },
            Case {
                errno: 22,
                label: "EINVAL (InvalidArgument)",
                win32: 87,
                ntstatus: STATUS_INVALID_PARAMETER,
            },
            Case {
                errno: 24,
                label: "EMFILE (TooManyOpenFiles)",
                win32: 4,
                ntstatus: STATUS_TOO_MANY_OPENED_FILES,
            },
            Case {
                errno: 28,
                label: "ENOSPC (NoSpace)",
                win32: 112,
                ntstatus: STATUS_DISK_FULL,
            },
            Case {
                errno: 30,
                label: "EROFS (ReadOnlyFilesystem)",
                win32: 19,
                ntstatus: STATUS_MEDIA_WRITE_PROTECTED,
            },
            Case {
                errno: 36,
                label: "ENAMETOOLONG (NameTooLong)",
                win32: 206,
                ntstatus: STATUS_NAME_TOO_LONG,
            },
            Case {
                errno: 38,
                label: "ENOSYS (NotImplemented)",
                win32: 120,
                ntstatus: STATUS_NOT_IMPLEMENTED,
            },
            Case {
                errno: 39,
                label: "ENOTEMPTY (DirectoryNotEmpty)",
                win32: 145,
                ntstatus: STATUS_DIRECTORY_NOT_EMPTY,
            },
            Case {
                errno: 40,
                label: "ELOOP (TooManySymlinks)",
                win32: 1921,
                ntstatus: STATUS_OBJECT_NAME_INVALID,
            },
            Case {
                errno: 95,
                label: "ENOTSUP (Unsupported)",
                win32: 50,
                ntstatus: STATUS_NOT_SUPPORTED,
            },
        ];

        for c in &cases {
            assert_eq!(
                posix_errno_to_win32(c.errno),
                c.win32,
                "errno {} ({}) must map to Win32 {}; an errno the daemon can \
                 emit that falls onto the catch-all reaches applications as a \
                 code unrelated to what actually went wrong",
                c.errno,
                c.label,
                c.win32,
            );
            assert_eq!(
                posix_errno_to_ntstatus(c.errno),
                c.ntstatus,
                "errno {} ({}) must map to NTSTATUS {:#010x}",
                c.errno,
                c.label,
                c.ntstatus as u32,
            );
        }
    }

    /// The errnos that fire for *unexpected* failures must render truthfully.
    ///
    /// Git-for-Windows' `err_win_to_posix` initialises `int error = ENOSYS` and
    /// returns it for any Win32 code it has no case for
    /// (<https://github.com/git/git/blob/master/compat/mingw.c>), so whether a
    /// user sees the truth depends on "is this code in git's table?", not on
    /// whether the code is semantically apt.
    ///
    /// The contract pinned here is deliberately narrow, because two of the
    /// arms legitimately emit codes git does not know:
    ///
    /// * `ENOTSUP -> ERROR_NOT_SUPPORTED` (50) — rendering as ENOSYS is
    ///   *correct* for "operation not supported".
    /// * `ELOOP -> ERROR_CANT_RESOLVE_FILENAME` (1921) — the genuine Win32
    ///   code for a reparse-point loop.  Trading it for a git-known code would
    ///   sacrifice correctness for every other consumer, so it stays.
    ///
    /// What must NOT happen is an *unexpected* error — the catch-all, or a
    /// plain `EIO` — impersonating "not implemented".  Those are the two arms
    /// that fire when something has simply gone wrong, they are by far the
    /// most common, and mislabelling them is what turned an ordinary
    /// `.git/objects/pack` failure into a hunt for a missing hook.
    #[test]
    fn unexpected_failures_do_not_render_as_not_implemented() {
        /// Codes that appear in git's `err_win_to_posix` switch, verified
        /// against the source linked above.
        const GIT_KNOWN_CODES: &[u32] = &[
            2,    // ERROR_FILE_NOT_FOUND
            4,    // ERROR_TOO_MANY_OPEN_FILES
            5,    // ERROR_ACCESS_DENIED
            6,    // ERROR_INVALID_HANDLE
            17,   // ERROR_NOT_SAME_DEVICE
            19,   // ERROR_WRITE_PROTECT
            31,   // ERROR_GEN_FAILURE
            87,   // ERROR_INVALID_PARAMETER
            112,  // ERROR_DISK_FULL
            145,  // ERROR_DIR_NOT_EMPTY
            170,  // ERROR_BUSY
            183,  // ERROR_ALREADY_EXISTS
            206,  // ERROR_FILENAME_EXCED_RANGE
            267,  // ERROR_DIRECTORY
            1117, // ERROR_IO_DEVICE
        ];

        // 1. The catch-all, swept across everything the daemon will never send.
        for errno in [0u32, 3, 7, 42, 99, 130, 1000, 4096, u32::MAX] {
            let win32 = posix_errno_to_win32(errno);
            assert!(
                GIT_KNOWN_CODES.contains(&win32),
                "unmapped errno {errno} produced Win32 {win32}, which is absent \
                 from git's err_win_to_posix table — git would default it to \
                 ENOSYS and print \"Function not implemented\" for what is \
                 simply an unrecognised error."
            );
        }

        // 2. EIO — the errno every string-matched handler falls back to, and
        //    therefore the single most likely code to reach an application.
        let eio = posix_errno_to_win32(5);
        assert!(
            GIT_KNOWN_CODES.contains(&eio),
            "EIO produced Win32 {eio}, absent from git's table.  EIO is the \
             fallback of the daemon's string-based error translation, so this \
             is the exact path that printed \"Function not implemented\" for a \
             .git/objects/pack failure.  ERROR_INTERNAL_ERROR (1359) is the \
             trap here; ERROR_IO_DEVICE (1117) is listed by git."
        );
        assert_eq!(eio, 1117, "EIO must use ERROR_IO_DEVICE, not 1359");

        // 3. No errno may hit git's two explicit ENOSYS codes unless it means
        //    "not implemented".
        const GIT_ENOSYS_CODES: &[u32] = &[1, 120];
        for errno in (0u32..=130).chain([1000, 4096, u32::MAX]) {
            if errno == 38 {
                continue; // ENOSYS -> ERROR_CALL_NOT_IMPLEMENTED is the truth
            }
            let win32 = posix_errno_to_win32(errno);
            assert!(
                !GIT_ENOSYS_CODES.contains(&win32),
                "errno {errno} maps to Win32 {win32}, one of the two codes git \
                 maps to ENOSYS explicitly.  Only ENOSYS may do that."
            );
        }
    }

    /// EMFILE specifically — the errno that produced the bench-nim failure.
    #[test]
    fn emfile_reports_too_many_open_files_not_not_implemented() {
        // 4 == ERROR_TOO_MANY_OPEN_FILES; git maps it to EMFILE, so the
        // message a user sees names the real condition.
        assert_eq!(posix_errno_to_win32(24), 4);
        assert_eq!(posix_errno_to_ntstatus(24), STATUS_TOO_MANY_OPENED_FILES);
    }
}
