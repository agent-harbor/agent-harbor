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

/// Win32 `ERROR_GEN_FAILURE` — used by the shim when the daemon is unreachable
/// or returns a non-decodable error. Per `AgentHarborFS.md`:127-134 and
/// `Windows-FS-Hooks.md` "No Fallback to Real Syscalls", the shim must fail
/// the operation rather than pass it through to the host filesystem.
pub const ERROR_GEN_FAILURE: u32 = 31;

/// Convert a POSIX errno value to a Win32 error code.
///
/// The AgentHarborFS daemon protocol uses POSIX errno values on all platforms.
/// This function translates them to Win32 error codes for `SetLastError`.
#[allow(dead_code)]
pub fn posix_errno_to_win32(errno: u32) -> u32 {
    match errno {
        2 => 2,     // ENOENT -> ERROR_FILE_NOT_FOUND
        5 => 1359,  // EIO -> ERROR_INTERNAL_ERROR
        9 => 6,     // EBADF -> ERROR_INVALID_HANDLE
        13 => 5,    // EACCES -> ERROR_ACCESS_DENIED
        17 => 183,  // EEXIST -> ERROR_ALREADY_EXISTS
        18 => 17,   // EXDEV -> ERROR_NOT_SAME_DEVICE
        20 => 267,  // ENOTDIR -> ERROR_DIRECTORY
        21 => 5,    // EISDIR -> ERROR_ACCESS_DENIED
        22 => 87,   // EINVAL -> ERROR_INVALID_PARAMETER
        28 => 112,  // ENOSPC -> ERROR_DISK_FULL
        30 => 19,   // EROFS -> ERROR_WRITE_PROTECT
        36 => 206,  // ENAMETOOLONG -> ERROR_FILENAME_EXCED_RANGE
        39 => 145,  // ENOTEMPTY -> ERROR_DIR_NOT_EMPTY
        40 => 1921, // ELOOP -> ERROR_CANT_RESOLVE_FILENAME
        _ => 1,     // ERROR_INVALID_FUNCTION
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
        2 => STATUS_OBJECT_NAME_NOT_FOUND,
        5 => STATUS_INTERNAL_ERROR,
        9 => STATUS_INVALID_HANDLE,
        13 => STATUS_ACCESS_DENIED,
        17 => STATUS_OBJECT_NAME_COLLISION,
        18 => STATUS_ACCESS_DENIED, // EXDEV — closest NT analog
        20 => STATUS_NOT_A_DIRECTORY,
        21 => STATUS_FILE_IS_A_DIRECTORY,
        22 => STATUS_INVALID_PARAMETER,
        28 => STATUS_DISK_FULL,
        30 => STATUS_MEDIA_WRITE_PROTECTED,
        36 => STATUS_NAME_TOO_LONG,
        39 => STATUS_DIRECTORY_NOT_EMPTY,
        40 => STATUS_OBJECT_NAME_INVALID,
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
}
