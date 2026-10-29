// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A query of a handle's object in an information class the WinFsp volume
//! does not implement, answered by the WinFsp adapter from the host handle
//! it holds on the object (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 1.2, "The same classes on a handle").
//!
//! A handle on a host object the session passes through on a redirected
//! drive — a carve-out's, a read-only directory's — is on the AgentHarborFS
//! volume behind the § 5.8 device map, and the WinFsp driver implements none
//! of `FileStatInformation`, `FileStatLxInformation`,
//! `FileCaseSensitiveInformation` and `FileStatBasicInformation`: it answers
//! `STATUS_INVALID_PARAMETER`. The adapter holds a host handle of its own on
//! every such object it serves (a writable carve-out's or a read-only file or
//! directory), opened when the program's open was made, so it can ask
//! the host the same query of the very object the program's handle is open
//! on — whatever has happened to its name since: a delete pending on it, a
//! delete with POSIX semantics that took the name, a rename made on the host
//! outside the sandbox. The interpose shim's `NtQueryInformationFile` hook
//! sends the request on the program's own handle as a WinFsp device control
//! (`DeviceIoControl` on a file of a WinFsp volume reaches the file system's
//! `Control` callback with that open's context when the volume is created
//! with `DeviceControl`; WinFsp passes on only codes whose device type has
//! the custom bit `0x8000` set,
//! <https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>
//! `FSP_FILE_SYSTEM_INTERFACE::Control`).
//!
//! The request is the `FILE_INFORMATION_CLASS` as a little-endian `u32`; the
//! output buffer is the reply's, and the bytes returned are the host's reply
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationfile>).
//! A failure is the host's `NTSTATUS`, or the adapter's:
//! `STATUS_INVALID_DEVICE_REQUEST` when it holds no host handle on the
//! object (an object of the branch),
//! `STATUS_INVALID_PARAMETER` for a class it does not answer this way, and
//! `STATUS_ACCESS_DENIED` when the open was not granted what the class
//! needs — a query through the volume could not have asked it either.

/// `CTL_CODE(0x8000, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS)`: the device
/// control a handle's query is sent as. `FILE_ANY_ACCESS`, because a
/// handle may be asked these classes whatever it was opened for; the adapter
/// checks the open's granted access against the class instead
/// ([`required_access`]).
/// (<https://learn.microsoft.com/windows-hardware/drivers/kernel/defining-i-o-control-codes>)
pub const HANDLE_QUERY_IOCTL: u32 = 0x8000_2004;

/// `FILE_INFORMATION_CLASS::FileStatInformation`.
pub const FILE_STAT_INFORMATION: u32 = 68;
/// `FILE_INFORMATION_CLASS::FileStatLxInformation`.
pub const FILE_STAT_LX_INFORMATION: u32 = 70;
/// `FILE_INFORMATION_CLASS::FileCaseSensitiveInformation`.
pub const FILE_CASE_SENSITIVE_INFORMATION: u32 = 71;
/// `FILE_INFORMATION_CLASS::FileStatBasicInformation`.
pub const FILE_STAT_BASIC_INFORMATION: u32 = 77;

/// `FILE_READ_EA` (`winnt.h`).
pub const FILE_READ_EA: u32 = 0x0008;

/// The access an open must have been granted for the adapter to answer a
/// query of `class` on it — what the I/O manager requires of a handle for
/// the same `NtQueryInformationFile` — or `None` for a class the adapter
/// does not answer this way. Measured on Windows 11 26200, NTFS and ReFS, a
/// file and a directory: `FileStatLxInformation` needs `FILE_READ_EA`
/// (`STATUS_ACCESS_DENIED` without it); the other three answer on a handle
/// opened for `SYNCHRONIZE` alone.
pub fn required_access(class: u32) -> Option<u32> {
    match class {
        FILE_STAT_INFORMATION | FILE_CASE_SENSITIVE_INFORMATION | FILE_STAT_BASIC_INFORMATION => {
            Some(0)
        }
        FILE_STAT_LX_INFORMATION => Some(FILE_READ_EA),
        _ => None,
    }
}

/// The request of a query of `class`.
pub fn request(class: u32) -> [u8; 4] {
    class.to_le_bytes()
}

/// The class a request asks, or `None` for input of any other shape.
pub fn parse_request(input: &[u8]) -> Option<u32> {
    <[u8; 4]>::try_from(input).ok().map(u32::from_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_control_code_is_a_custom_buffered_any_access_one() {
        // DeviceType 0x8000 (WinFsp passes only custom types on), Function
        // 0x801, METHOD_BUFFERED (0), FILE_ANY_ACCESS (0).
        let ctl_code = |device: u32, function: u32, method: u32, access: u32| {
            (device << 16) | (access << 14) | (function << 2) | method
        };
        assert_eq!(HANDLE_QUERY_IOCTL, ctl_code(0x8000, 0x801, 0, 0));
        assert_ne!(HANDLE_QUERY_IOCTL >> 16 & 0x8000, 0);
    }

    #[test]
    fn a_request_names_its_class_and_nothing_else_is_one() {
        for class in [68, 70, 71, 77] {
            assert_eq!(parse_request(&request(class)), Some(class));
        }
        assert_eq!(parse_request(&[]), None);
        assert_eq!(parse_request(&[68, 0, 0]), None);
        assert_eq!(parse_request(&[68, 0, 0, 0, 0]), None);
    }

    #[test]
    fn each_stat_class_needs_what_the_io_manager_asks_of_a_handle() {
        assert_eq!(required_access(68), Some(0));
        assert_eq!(required_access(70), Some(FILE_READ_EA));
        assert_eq!(required_access(71), Some(0));
        assert_eq!(required_access(77), Some(0));
        // Every other class — FileAllInformation, FileIdInformation,
        // FileNameInformation, … — is not answered this way.
        for class in [4, 5, 6, 9, 18, 35, 48, 59] {
            assert_eq!(required_access(class), None, "class {class}");
        }
    }
}
