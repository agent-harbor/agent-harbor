// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A handle on the AgentHarborFS WinFsp volume asks the WinFsp adapter for
//! the host's answer about the object it is open on
//! (`agentharborfs_proto::handle_query`;
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, "The same classes
//! on a handle").
//!
//! The adapter holds a host handle of its own on every carve-out and read-only
//! object a program opens through the volume, so its answer is about
//! the very object the program's handle is open on — whatever has become of
//! its name since the open: a delete pending on it, a delete with POSIX
//! semantics that took the name, a rename made on the host outside the
//! sandbox, another object made at the name. A query by name of the handle's
//! name can answer none of those, or answers for another object.

use agentharborfs_proto::handle_query;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

use super::nt_hooks::{IO_STATUS_BLOCK, NTSTATUS};

/// `STATUS_PENDING`: the request is queued (an asynchronous handle).
const STATUS_PENDING: NTSTATUS = 0x0000_0103;
/// `FILE_INFORMATION_CLASS::FileAttributeTagInformation`.
const FILE_ATTRIBUTE_TAG_INFORMATION: u32 = 35;

#[link(name = "ntdll")]
unsafe extern "system" {
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntdeviceiocontrolfile>
    fn NtDeviceIoControlFile(
        FileHandle: HANDLE,
        Event: HANDLE,
        ApcRoutine: *const core::ffi::c_void,
        ApcContext: *const core::ffi::c_void,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        IoControlCode: u32,
        InputBuffer: *const core::ffi::c_void,
        InputBufferLength: u32,
        OutputBuffer: *mut core::ffi::c_void,
        OutputBufferLength: u32,
    ) -> NTSTATUS;
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationfile>
    fn NtQueryInformationFile(
        FileHandle: HANDLE,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *mut core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32,
    ) -> NTSTATUS;
}

/// An event closed on drop.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: an event `CreateEventW` returned, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The host's reply to a query of `class` (`length` bytes) of the object
/// `handle` is open on, asked of the WinFsp adapter through `handle` itself
/// ([`handle_query::HANDLE_QUERY_IOCTL`]): `Ok` with the bytes it returned,
/// or `Err` with the status — the host's, or the adapter's when it holds no
/// host handle on the object (`STATUS_INVALID_DEVICE_REQUEST`).
///
/// `handle` must be on the AgentHarborFS volume: the request is a device
/// control code of the adapter's own, meaningless (or worse) to any other
/// device. The caller checks that first
/// (`super::volume_info::branch_view_path_of_handle`).
///
/// The request is made with an event of its own and no APC context, so on a
/// handle opened for asynchronous I/O it is waited for here and nothing is
/// queued to an I/O completion port the program associated with the handle
/// (<https://learn.microsoft.com/windows/win32/fileio/i-o-completion-ports>:
/// a request made without an APC context is not reported to the port).
/// The shim's hooks are not in the way: none hooks these calls, and the
/// guard sends any it reaches through.
pub(crate) fn query_class(handle: HANDLE, class: u32, length: usize) -> Result<Vec<u8>, NTSTATUS> {
    let _guard = stackable_hooks::HookGuard::new();
    let request = handle_query::request(class);
    // `u64` storage keeps the reply 8-aligned, as a query's buffer is.
    let mut storage = vec![0u64; length.div_ceil(8).max(1)];
    // SAFETY: an unnamed, manual-reset, initially unset event.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(STATUS_INSUFFICIENT_RESOURCES);
    }
    let event = Event(event);
    let mut iosb = IO_STATUS_BLOCK {
        StatusOrPointer: 0,
        Information: 0,
    };
    // SAFETY: `request`, `storage` and `iosb` outlive the request, which is
    // waited for below before any of them is dropped; `length` bytes of
    // `storage` are writable.
    let mut status = unsafe {
        NtDeviceIoControlFile(
            handle,
            event.0,
            std::ptr::null(),
            std::ptr::null(),
            &mut iosb,
            handle_query::HANDLE_QUERY_IOCTL,
            request.as_ptr().cast(),
            request.len() as u32,
            storage.as_mut_ptr().cast(),
            length as u32,
        )
    };
    if status == STATUS_PENDING {
        // SAFETY: the event the request signals when it completes.
        if unsafe { WaitForSingleObject(event.0, INFINITE) } != WAIT_OBJECT_0 {
            return Err(STATUS_PENDING);
        }
        status = iosb.StatusOrPointer as NTSTATUS;
    }
    if status < 0 {
        return Err(status);
    }
    // SAFETY: the plain bytes of `storage`, at least `length` of them.
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast(), length) };
    Ok(bytes[..iosb.Information.min(length)].to_vec())
}

/// `STATUS_INSUFFICIENT_RESOURCES`: no event could be made.
const STATUS_INSUFFICIENT_RESOURCES: NTSTATUS = 0xC000_009A_u32 as i32;

/// The attributes and reparse tag the volume serving `handle` reports for its
/// object (`FileAttributeTagInformation`, past the shim's hooks), or `None`.
pub(crate) fn attribute_tag(handle: HANDLE) -> Option<(u32, u32)> {
    let _guard = stackable_hooks::HookGuard::new();
    let mut reply = [0u32; 2];
    let mut iosb = IO_STATUS_BLOCK {
        StatusOrPointer: 0,
        Information: 0,
    };
    // SAFETY: `reply` is writable for 8 bytes, `iosb` for the call.
    let status = unsafe {
        NtQueryInformationFile(
            handle,
            &mut iosb,
            reply.as_mut_ptr().cast(),
            8,
            FILE_ATTRIBUTE_TAG_INFORMATION,
        )
    };
    (status >= 0).then_some((reply[0], reply[1]))
}
