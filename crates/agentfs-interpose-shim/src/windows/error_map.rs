// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Maps POSIX errno values (from the daemon protocol) to Win32 error codes.

/// Win32 `ERROR_GEN_FAILURE` — used by the shim when the daemon is unreachable
/// or returns a non-decodable error. Per `AgentFS.md`:127-134 and
/// `Windows-FS-Hooks.md` "No Fallback to Real Syscalls", the shim must fail
/// the operation rather than pass it through to the host filesystem.
pub const ERROR_GEN_FAILURE: u32 = 31;

/// Convert a POSIX errno value to a Win32 error code.
///
/// The AgentFS daemon protocol uses POSIX errno values on all platforms.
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
