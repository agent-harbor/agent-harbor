// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-agnostic filesystem constants and types.
//!
//! This module provides cross-platform abstractions for filesystem operations.
//! The values match POSIX/Unix conventions but are defined independently to
//! enable compilation on non-Unix platforms (e.g., Windows for WinFSP).
//!
//! Platform-specific adapters (FUSE, FSKit, WinFSP) convert between these
//! abstract types and native platform types as needed.

// =============================================================================
// File Type Constants (S_IF*)
// =============================================================================
// These match the POSIX file type mask values.
// Reference: POSIX.1-2017 <sys/stat.h>

/// File type mask - used to extract file type from mode bits.
pub const S_IFMT: u32 = 0o170000;

/// Regular file type.
pub const S_IFREG: u32 = 0o100000;

/// Directory type.
pub const S_IFDIR: u32 = 0o040000;

/// Symbolic link type.
pub const S_IFLNK: u32 = 0o120000;

/// FIFO (named pipe) type.
pub const S_IFIFO: u32 = 0o010000;

/// Character device type.
pub const S_IFCHR: u32 = 0o020000;

/// Block device type.
pub const S_IFBLK: u32 = 0o060000;

/// Socket type.
pub const S_IFSOCK: u32 = 0o140000;

// =============================================================================
// Permission Constants (S_I{R,W,X}{USR,GRP,OTH})
// =============================================================================
// Reference: POSIX.1-2017 <sys/stat.h>

/// User (owner) read permission.
pub const S_IRUSR: u32 = 0o0400;

/// User (owner) write permission.
pub const S_IWUSR: u32 = 0o0200;

/// User (owner) execute permission.
pub const S_IXUSR: u32 = 0o0100;

/// Group read permission.
pub const S_IRGRP: u32 = 0o0040;

/// Group write permission.
pub const S_IWGRP: u32 = 0o0020;

/// Group execute permission.
pub const S_IXGRP: u32 = 0o0010;

/// Other (world) read permission.
pub const S_IROTH: u32 = 0o0004;

/// Other (world) write permission.
pub const S_IWOTH: u32 = 0o0002;

/// Other (world) execute permission.
pub const S_IXOTH: u32 = 0o0001;

// =============================================================================
// Special Mode Bits
// =============================================================================

/// Set-user-ID on execution bit.
pub const S_ISUID: u32 = 0o4000;

/// Set-group-ID on execution bit.
pub const S_ISGID: u32 = 0o2000;

/// Sticky bit (restricted deletion flag).
pub const S_ISVTX: u32 = 0o1000;

// =============================================================================
// Open Flags (O_*)
// =============================================================================
// These values differ between platforms! Linux and macOS have different values.
// Reference: POSIX.1-2017 <fcntl.h>
//
// Linux values (from /usr/include/bits/fcntl-linux.h):
//   O_RDONLY=0, O_WRONLY=1, O_RDWR=2, O_CREAT=0o100, O_TRUNC=0o1000, O_APPEND=0o2000
//
// macOS values (from /usr/include/sys/fcntl.h):
//   O_RDONLY=0, O_WRONLY=1, O_RDWR=2, O_CREAT=0x200, O_TRUNC=0x400, O_APPEND=0x8

/// Open for reading only.
pub const O_RDONLY: u32 = 0;

/// Open for writing only.
pub const O_WRONLY: u32 = 1;

/// Open for reading and writing.
pub const O_RDWR: u32 = 2;

/// Create file if it does not exist.
#[cfg(target_os = "macos")]
pub const O_CREAT: u32 = 0x200; // 512
#[cfg(target_os = "linux")]
pub const O_CREAT: u32 = 0o0100; // 64
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const O_CREAT: u32 = 0o0100; // Default to Linux value

/// Error if file exists (with O_CREAT).
#[cfg(target_os = "macos")]
pub const O_EXCL: u32 = 0x800; // 2048
#[cfg(target_os = "linux")]
pub const O_EXCL: u32 = 0o0200; // 128
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const O_EXCL: u32 = 0o0200; // Default to Linux value

/// Truncate file to zero length.
#[cfg(target_os = "macos")]
pub const O_TRUNC: u32 = 0x400; // 1024
#[cfg(target_os = "linux")]
pub const O_TRUNC: u32 = 0o01000; // 512
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const O_TRUNC: u32 = 0o01000; // Default to Linux value

/// Append to file on each write.
#[cfg(target_os = "macos")]
pub const O_APPEND: u32 = 0x8; // 8
#[cfg(target_os = "linux")]
pub const O_APPEND: u32 = 0o02000; // 1024
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const O_APPEND: u32 = 0o02000; // Default to Linux value

/// Do not follow symbolic links when opening.
#[cfg(target_os = "macos")]
pub const O_NOFOLLOW: u32 = 0x0100;
#[cfg(target_os = "linux")]
pub const O_NOFOLLOW: u32 = 0o0400000; // 0x20000
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const O_NOFOLLOW: u32 = 0o0400000; // Default to Linux value

/// Indicates the target is a directory.  On Linux this is part of
/// fcntl.h (`O_DIRECTORY = 0200000` octal = 0x10000).  The Windows
/// interpose shim sets it when the NT-API caller passed
/// `FILE_DIRECTORY_FILE` in `CreateOptions`; the daemon then materialises
/// the upper-layer entry as a directory (via `create_dir_all`) instead of
/// a regular file.
pub const O_DIRECTORY: u32 = 0o0200000; // 0x10000

// =============================================================================
// Directory Descriptor Flags (*at functions)
// =============================================================================
// Reference: POSIX.1-2017 <fcntl.h>

/// Special "file descriptor" representing the current working directory.
/// Used with *at() functions (openat, fstatat, etc.).
#[cfg(target_os = "macos")]
pub const AT_FDCWD: i64 = -2;
#[cfg(target_os = "linux")]
pub const AT_FDCWD: i64 = -100;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const AT_FDCWD: i64 = -100; // Default to Linux value

/// Do not follow symbolic links (for *at() functions).
#[cfg(target_os = "macos")]
pub const AT_SYMLINK_NOFOLLOW: u32 = 0x20;
#[cfg(target_os = "linux")]
pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100; // Default to Linux value

// =============================================================================
// Timestamp Special Values
// =============================================================================
// Reference: POSIX.1-2017 <sys/stat.h> (utimensat)

/// Set timestamp to current time (used with utimensat).
#[cfg(target_os = "macos")]
pub const UTIME_NOW: i64 = -1;
#[cfg(target_os = "linux")]
pub const UTIME_NOW: i64 = 0x3fffffff;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const UTIME_NOW: i64 = 0x3fffffff; // Default to Linux value

/// Do not change this timestamp (used with utimensat).
#[cfg(target_os = "macos")]
pub const UTIME_OMIT: i64 = -2;
#[cfg(target_os = "linux")]
pub const UTIME_OMIT: i64 = 0x3ffffffe;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const UTIME_OMIT: i64 = 0x3ffffffe; // Default to Linux value

// =============================================================================
// Helper Functions
// =============================================================================

/// Extract file type from mode bits.
#[inline]
pub const fn file_type(mode: u32) -> u32 {
    mode & S_IFMT
}

/// Check if mode represents a regular file.
#[inline]
pub const fn is_regular(mode: u32) -> bool {
    file_type(mode) == S_IFREG
}

/// Check if mode represents a directory.
#[inline]
pub const fn is_directory(mode: u32) -> bool {
    file_type(mode) == S_IFDIR
}

/// Check if mode represents a symbolic link.
#[inline]
pub const fn is_symlink(mode: u32) -> bool {
    file_type(mode) == S_IFLNK
}

/// Extract permission bits (lower 12 bits) from mode.
#[inline]
pub const fn permissions(mode: u32) -> u32 {
    mode & 0o7777
}

// =============================================================================
// Convenience Aliases for Common Permission Combinations
// =============================================================================

/// Read, write, execute for user (owner).
pub const S_IRWXU: u32 = S_IRUSR | S_IWUSR | S_IXUSR;

/// Read, write, execute for group.
pub const S_IRWXG: u32 = S_IRGRP | S_IWGRP | S_IXGRP;

/// Read, write, execute for other.
pub const S_IRWXO: u32 = S_IROTH | S_IWOTH | S_IXOTH;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_type_constants() {
        // Verify file type values match POSIX
        assert_eq!(S_IFMT, 0o170000);
        assert_eq!(S_IFREG, 0o100000);
        assert_eq!(S_IFDIR, 0o040000);
        assert_eq!(S_IFLNK, 0o120000);
        assert_eq!(S_IFIFO, 0o010000);
        assert_eq!(S_IFCHR, 0o020000);
        assert_eq!(S_IFBLK, 0o060000);
        assert_eq!(S_IFSOCK, 0o140000);
    }

    #[test]
    fn test_permission_constants() {
        // Verify permission values match POSIX
        assert_eq!(S_IRUSR, 0o0400);
        assert_eq!(S_IWUSR, 0o0200);
        assert_eq!(S_IXUSR, 0o0100);
        assert_eq!(S_IRGRP, 0o0040);
        assert_eq!(S_IWGRP, 0o0020);
        assert_eq!(S_IXGRP, 0o0010);
        assert_eq!(S_IROTH, 0o0004);
        assert_eq!(S_IWOTH, 0o0002);
        assert_eq!(S_IXOTH, 0o0001);
    }

    #[test]
    fn test_special_bits() {
        assert_eq!(S_ISUID, 0o4000);
        assert_eq!(S_ISGID, 0o2000);
        assert_eq!(S_ISVTX, 0o1000);
    }

    #[test]
    fn test_open_flags() {
        assert_eq!(O_RDONLY, 0);
        assert_eq!(O_WRONLY, 1);
        assert_eq!(O_RDWR, 2);
    }

    #[test]
    fn test_file_type_extraction() {
        let dir_mode = S_IFDIR | S_IRWXU | S_IRGRP | S_IXGRP;
        assert!(is_directory(dir_mode));
        assert!(!is_regular(dir_mode));
        assert!(!is_symlink(dir_mode));

        let file_mode = S_IFREG | S_IRUSR | S_IWUSR;
        assert!(is_regular(file_mode));
        assert!(!is_directory(file_mode));
    }

    #[test]
    fn test_permissions_extraction() {
        let mode = S_IFREG | S_IRUSR | S_IWUSR | S_IRGRP | S_IROTH;
        assert_eq!(permissions(mode), 0o644);
    }
}
