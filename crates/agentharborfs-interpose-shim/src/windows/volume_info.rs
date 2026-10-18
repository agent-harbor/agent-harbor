// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A drive the § 5.8 map redirects reports its **host** volume's identity,
//! geometry and sizes, with the features AgentHarborFS supports
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8 "What a
//! redirected drive letter reports").
//!
//! # Why the shim answers, not the adapter
//!
//! Every path on a redirected letter is served by the AgentHarborFS stack —
//! the WinFsp volume behind the letter's link, a handle the daemon forwarded
//! on the session's backstore, or a read-only passthrough respelled to the
//! host volume (§ 5.10) — so `NtQueryVolumeInformationFile` on such a handle
//! described whichever of those happened to serve it: on the WinFsp volume,
//! file system `AgentHarborFS`, one serial number for every drive and a
//! fixed 1 GiB disk
//! (issue `2026-10-04-a-redirected-drive-reports-the-agentharborfs-volumes-information-and-size`, fixed in `838b6c5efd`).
//! WinFsp asks its file system for volume information per volume, never per
//! path, and one WinFsp volume serves every redirected drive of every
//! session, so only the shim knows which drive a handle belongs to.
//!
//! # What it answers
//!
//! `NtQueryVolumeInformationFile` is the layer under `GetVolumeInformationW`,
//! `GetVolumeInformationByHandleW`, `GetDiskFreeSpaceW`,
//! `GetDiskFreeSpaceExW`, `GetDiskSpaceInformationW`,
//! `GetFileInformationByHandle`'s volume serial number and
//! `GetFileInformationByHandleEx(FileStorageInfo)`, and of MSYS2/Cygwin's
//! file-system detection, so one hook covers all of them. For a handle on a
//! redirected drive and a class in
//! [`agentharborfs_proto::volume_features::volume_class_answer`], the answer
//! is the host volume's answer to the same query, opened through the
//! letter's pre-redirect NT device name (the launcher's
//! `AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`), with the sandbox's two
//! differences applied by `agentharborfs_proto::volume_features`: the
//! feature flags restricted to the supported set, and the available space
//! bounded by the overlay store's — which is exactly what the serving
//! volume reports for the handle (the WinFsp adapter reports its backstore's
//! volume, a forwarded handle is on the backstore). The host's answer
//! includes its own status and length, so a buffer too short for the host's
//! file-system name or label fails the way it fails on the host.
//!
//! The kernel is asked first: an invalid handle, an unsupported buffer or a
//! class the I/O manager rejects keeps the kernel's error. A class the
//! serving volume declines (`STATUS_INVALID_DEVICE_REQUEST` and the like)
//! is still answered from the host, as the host would answer it.

#![allow(non_snake_case)]

use agentharborfs_proto::volume_features::{
    self, AvailableSpace, FILE_FS_DEVICE_INFORMATION, FILE_FS_FULL_SIZE_INFORMATION,
    VolumeClassAnswer,
};
use windows_sys::Win32::Foundation::HANDLE;

use super::error_map::{
    STATUS_BUFFER_OVERFLOW, STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER,
    STATUS_NOT_IMPLEMENTED, STATUS_NOT_SUPPORTED,
};
use super::log::{Outcome, log_hook_str};
use super::nt_hooks::{IO_STATUS_BLOCK, NTSTATUS, OBJECT_ATTRIBUTES, UNICODE_STRING};

/// `STATUS_INVALID_DEVICE_REQUEST`: what WinFsp answers for a class it does
/// not implement.
const STATUS_INVALID_DEVICE_REQUEST: NTSTATUS = 0xC000_0010_u32 as i32;

/// Statuses with which the volume serving a handle declines a class it does
/// not implement, where the host volume may well answer it. Anything else
/// (an invalid handle, a buffer the I/O manager rejects, access denied) is
/// about the call, not the volume, and is the caller's answer as it stands.
/// So for a file information class too (`NtQueryInformationFile`): the WinFsp
/// driver answers one it does not implement `STATUS_INVALID_PARAMETER`.
pub(crate) fn serving_volume_declined(status: NTSTATUS) -> bool {
    matches!(
        status,
        STATUS_INVALID_DEVICE_REQUEST
            | STATUS_NOT_IMPLEMENTED
            | STATUS_NOT_SUPPORTED
            | STATUS_INVALID_PARAMETER
            | STATUS_INVALID_INFO_CLASS
    )
}

/// Is `name` `prefix` itself or below it, comparing whole path components,
/// ASCII case-insensitively (NT object and device names are)?  `prefix` has
/// no trailing separator.
fn at_or_below(name: &str, prefix: &str) -> bool {
    let (n, p) = (name.as_bytes(), prefix.as_bytes());
    n.len() >= p.len()
        && n[..p.len()].eq_ignore_ascii_case(p)
        && (n.len() == p.len() || n[p.len()] == b'\\')
}

/// The branch view a redirected letter's link target names, as the trailing
/// components it has on the AgentHarborFS volume: `\branches\<id>` for the
/// workspace's drive, `\branches\<id>@<L>` for another (the launcher points
/// the letter at `<mount>\branches\<id>[@<L>]`). `None` for a target of any
/// other shape. Pure.
fn branch_view_of_target(target: &str) -> Option<String> {
    let mut components = target.trim_end_matches('\\').rsplit('\\');
    let view = components.next().filter(|c| !c.is_empty())?;
    let parent = components.next()?;
    parent.eq_ignore_ascii_case("branches").then(|| format!(r"\branches\{view}"))
}

/// What follows the first place `name` contains `components` (which starts
/// with a separator) as whole path components, ASCII case-insensitively:
/// `""` when they end the name, else the rest from its separator on.
fn after_components<'a>(name: &'a str, components: &str) -> Option<&'a str> {
    // ASCII lowercasing keeps every byte where it was, so an offset into the
    // lowercased name is one into `name`.
    let (n, c) = (name.to_ascii_lowercase(), components.to_ascii_lowercase());
    n.match_indices(&c)
        .map(|(at, _)| at + c.len())
        .find(|end| matches!(n.as_bytes().get(*end), None | Some(b'\\')))
        .map(|end| &name[end..])
}

/// Does `name` contain `components` (which starts with a separator) as whole
/// path components, ASCII case-insensitively?
fn contains_components(name: &str, components: &str) -> bool {
    after_components(name, components).is_some()
}

/// The drive-letter path of an object the AgentHarborFS volume serves for a
/// redirected letter: `<L>:\<rest>` for a name (a handle's full NT name) that
/// passes through the letter's branch view, `…\branches\<id>[@<L>]\<rest>`
/// ([`branch_view_of_target`]) — each path under a view is that path on the
/// letter (§ 5.8 "Every redirected drive is served as itself"). `None` for any
/// other name: a host volume's, a forwarded handle's on the backstore, a
/// pipe's. Pure.
fn path_through_branch_view(name: &str, views: &[(String, char)]) -> Option<String> {
    views.iter().filter(|(view, _)| !view.is_empty()).find_map(|(view, letter)| {
        let rest = after_components(name, view)?;
        Some(format!(
            "{letter}:{}",
            if rest.is_empty() { "\\" } else { rest }
        ))
    })
}

/// The redirected drive letter an object named `name` (a handle's full NT
/// name) belongs to: the letter whose branch view (`\branches\<id>[@<L>]`,
/// [`branch_view_of_target`]) the name passes through — an object the WinFsp
/// volume serves, `\Device\<volume>\branches\<id>@C\…` — else the letter
/// whose host volume (its pre-redirect NT device name) the name is at or
/// below — a passthrough respelled to the host volume (§ 5.10). Whole
/// components only, so the workspace's `\branches\<id>` is not the
/// `\branches\<id>@C` view and `\Device\HarddiskVolume5` is not
/// `\Device\HarddiskVolume50`. Pure.
fn letter_of_object_name(
    name: &str,
    views: &[(String, char)],
    hosts: &[(String, char)],
) -> Option<char> {
    views
        .iter()
        .find(|(view, _)| !view.is_empty() && contains_components(name, view))
        .or_else(|| {
            hosts.iter().find(|(host, _)| {
                !host.is_empty() && at_or_below(name, host.trim_end_matches('\\'))
            })
        })
        .map(|(_, letter)| *letter)
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(
        FileHandle: *mut HANDLE,
        DesiredAccess: u32,
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        ShareAccess: u32,
        OpenOptions: u32,
    ) -> NTSTATUS;
    fn NtClose(Handle: HANDLE) -> NTSTATUS;
}

const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
const FILE_DIRECTORY_FILE: u32 = 0x0001;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0020;
const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;

/// Open the directory with the absolute NT name `nt_path` for attribute
/// reads, past this shim's hooks: the host root of a redirected letter, by
/// its device name. Closed when the returned guard drops.
fn open_nt_directory(nt_path: &str) -> Option<OwnedNtHandle> {
    let _guard = stackable_hooks::HookGuard::new();
    let wide: Vec<u16> = nt_path.encode_utf16().collect();
    let bytes = u16::try_from(wide.len() * 2).ok()?;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: std::ptr::null_mut(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut iosb = IO_STATUS_BLOCK {
        StatusOrPointer: 0,
        Information: 0,
    };
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: every pointer is live for the call; `wide` outlives it.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attributes,
            &mut iosb,
            FILE_SHARE_ALL,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT,
        )
    };
    (status >= 0 && !handle.is_null()).then_some(OwnedNtHandle(handle))
}

struct OwnedNtHandle(HANDLE);

impl Drop for OwnedNtHandle {
    fn drop(&mut self) {
        let _guard = stackable_hooks::HookGuard::new();
        // SAFETY: the handle was opened by `open_nt_directory` and is closed
        // once, here.
        unsafe { NtClose(self.0) };
    }
}

/// The branch views [`letter_of_object_name`] matches, one per letter the
/// launcher redirected, from the letter's live link target — read from the
/// object manager, so no file system is asked. Latched once every letter has
/// one; a letter whose link could not be read is retried on the next query
/// rather than forgotten for the process's life.
fn redirected_branch_views(
    identities: &[ah_win_device_map::DriveVolumeIdentity],
) -> Vec<(String, char)> {
    static LATCHED: std::sync::OnceLock<Vec<(String, char)>> = std::sync::OnceLock::new();
    if let Some(latched) = LATCHED.get() {
        return latched.clone();
    }
    let views: Vec<(String, char)> = identities
        .iter()
        .filter_map(|identity| {
            let letter = identity.drive_letter;
            let target = super::live_query_dos_device(&format!("{letter}:"))?;
            Some((branch_view_of_target(&target)?, letter))
        })
        .collect();
    if views.len() == identities.len() {
        let _ = LATCHED.set(views.clone());
    }
    views
}

/// `FILE_FS_DEVICE_INFORMATION::DeviceType` values of a disk volume —
/// `FILE_DEVICE_DISK`, `FILE_DEVICE_DISK_FILE_SYSTEM`, `FILE_DEVICE_VIRTUAL_DISK`
/// (<https://learn.microsoft.com/windows-hardware/drivers/kernel/specifying-device-types>).
/// The WinFsp volume, NTFS and ReFS all report `FILE_DEVICE_DISK`.
fn is_disk_device_type(device_type: u32) -> bool {
    matches!(device_type, 0x07 | 0x08 | 0x24)
}

/// Is `handle` on a disk volume? Asked with `FileFsDeviceInformation`, which
/// the I/O manager answers itself — no file system is asked, and a
/// synchronous handle with an I/O pending on another thread (a pipe being
/// read) does not block it, which is why `GetFileType` uses it. Only then is
/// the handle's object name asked for, which would block on such a handle.
///
/// What remains: a synchronous handle on a disk volume with a blocking call
/// pending on another thread *on that same handle* (a synchronous
/// `ReadDirectoryChangesW` on a directory) blocks the name query until the
/// pending call returns. Every class but `FileFsDeviceInformation` takes the
/// same file-object lock in the kernel, so only that class can newly wait
/// here, and only on a handle another thread is blocked in.
fn is_on_disk_volume(handle: HANDLE, class: u32, answer: &[u8], status: NTSTATUS) -> bool {
    let device_type = if class == FILE_FS_DEVICE_INFORMATION && status >= 0 && answer.len() >= 8 {
        u32::from_le_bytes([answer[0], answer[1], answer[2], answer[3]])
    } else {
        let device = query_volume(handle, FILE_FS_DEVICE_INFORMATION, 8);
        if device.status < 0 || device.information < 8 {
            return false;
        }
        u32::from_le_bytes([
            device.bytes[0],
            device.bytes[1],
            device.bytes[2],
            device.bytes[3],
        ])
    };
    is_disk_device_type(device_type)
}

/// The redirected drive letter `handle` serves, if any: the drive of the
/// workspace path a forwarded handle was opened by, or — for a handle on a
/// disk volume ([`is_on_disk_volume`]; `answer` is the caller's own answer to
/// `class`) — the letter whose branch view or host volume the handle's
/// object is on.
fn redirected_letter_of_handle(
    handle: HANDLE,
    identities: &[ah_win_device_map::DriveVolumeIdentity],
    class: u32,
    answer: &[u8],
    status: NTSTATUS,
) -> Option<char> {
    let is_redirected = |letter: char| identities.iter().any(|i| i.drive_letter == letter);
    if let Some(entry) = super::handle_map::get().lookup(handle) {
        let path = entry.original_path.to_string_lossy();
        let letter = super::drive_prefix(&path)?.chars().next()?;
        return is_redirected(letter).then_some(letter);
    }
    if !is_on_disk_volume(handle, class, answer, status) {
        return None;
    }
    let name = super::nt_hooks::query_handle_nt_name(handle)?;
    let hosts: Vec<(String, char)> =
        identities.iter().map(|i| (i.nt_form.clone(), i.drive_letter)).collect();
    letter_of_object_name(&name, &redirected_branch_views(identities), &hosts)
}

/// The drive-letter path of the object `handle` is open on, when the
/// AgentHarborFS volume serves it for a drive the § 5.8 map redirects — a
/// carve-out's object, a host object beside the workspace: anything an open
/// reached through the map rather than as a forwarded handle
/// ([`path_through_branch_view`]). `None` for every other handle, whose name
/// is not asked for unless it is on a disk volume ([`is_on_disk_volume`]).
pub(crate) fn branch_view_path_of_handle(handle: HANDLE) -> Option<String> {
    let identities = super::redirected_drive_identities();
    if identities.is_empty() || !is_on_disk_volume(handle, 0, &[], -1) {
        return None;
    }
    let name = super::nt_hooks::query_handle_nt_name(handle)?;
    path_through_branch_view(&name, &redirected_branch_views(identities))
}

/// One `NtQueryVolumeInformationFile` answer: status, bytes returned, the
/// buffer (8-byte aligned storage, `length` bytes meaningful).
struct VolumeAnswer {
    status: NTSTATUS,
    information: usize,
    bytes: Vec<u8>,
}

/// Ask the volume `handle` is on, past this shim's hooks.
fn query_volume(handle: HANDLE, class: u32, length: u32) -> VolumeAnswer {
    let _guard = stackable_hooks::HookGuard::new();
    let mut storage = vec![0u64; (length as usize).div_ceil(8).max(1)];
    let mut iosb = IO_STATUS_BLOCK {
        StatusOrPointer: 0,
        Information: 0,
    };
    // SAFETY: `storage` is writable for at least `length` bytes; `iosb` for
    // the call. The hook guard sends the call to the real function.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            handle,
            &mut iosb,
            storage.as_mut_ptr().cast(),
            length,
            class,
        )
    };
    // SAFETY: the plain bytes of `storage`.
    let bytes =
        unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), storage.len() * 8) }
            [..length as usize]
            .to_vec();
    VolumeAnswer {
        status,
        information: if status >= 0 || status == STATUS_BUFFER_OVERFLOW {
            iosb.Information.min(length as usize)
        } else {
            0
        },
        bytes,
    }
}

/// The host volume's answer for `class` with a `length`-byte buffer, from
/// the root of the volume the letter's pre-redirect NT device name names.
fn host_volume_answer(nt_form: &str, class: u32, length: u32) -> Option<VolumeAnswer> {
    let root = open_nt_directory(&format!("{}\\", nt_form.trim_end_matches('\\')))?;
    Some(query_volume(root.0, class, length))
}

/// The host volume's complete answer for an identity class
/// ([`VolumeClassAnswer::Host`]) of `letter`, asked once per process:
/// identity, geometry and features do not change while a session runs, and
/// MSYS2's runtime asks for `FileFsVolumeInformation` to identify the file
/// system of the paths it resolves. `None` when the host volume cannot be asked.
fn cached_host_identity_answer(
    letter: char,
    nt_form: &str,
    class: u32,
) -> Option<std::sync::Arc<VolumeAnswer>> {
    type Cache = std::sync::Mutex<Vec<(char, u32, std::sync::Arc<VolumeAnswer>)>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(entries) = cache.lock() {
        if let Some((_, _, answer)) = entries.iter().find(|(l, c, _)| *l == letter && *c == class) {
            return Some(answer.clone());
        }
    }
    // Ample for every identity class: the longest is a 32-character label.
    let answer = std::sync::Arc::new(host_volume_answer(nt_form, class, 1024)?);
    if answer.status < 0 {
        return None;
    }
    if let Ok(mut entries) = cache.lock() {
        entries.push((letter, class, answer.clone()));
    }
    Some(answer)
}

/// The host volume's answer for `class` with the caller's `length`: from the
/// per-process cache when it is an identity class and the complete answer
/// fits (then the file system answers exactly that), otherwise asked now —
/// sizes change, and a short buffer is answered by the file system's own
/// truncation rules.
fn host_answer_for(
    letter: char,
    nt_form: &str,
    class: u32,
    length: u32,
    kind: VolumeClassAnswer,
) -> Option<VolumeAnswer> {
    if kind == VolumeClassAnswer::Host {
        if let Some(full) = cached_host_identity_answer(letter, nt_form, class) {
            if full.information <= length as usize {
                return Some(VolumeAnswer {
                    status: full.status,
                    information: full.information,
                    bytes: full.bytes[..full.information].to_vec(),
                });
            }
        }
    }
    host_volume_answer(nt_form, class, length)
}

/// Space available to writes the overlay captures, as the volume serving
/// `handle` reports it: from the caller's own answer when it is a complete
/// size class, otherwise from a `FileFsFullSizeInformation` query.
fn store_space(
    handle: HANDLE,
    class: u32,
    answer: &[u8],
    status: NTSTATUS,
) -> Option<AvailableSpace> {
    if status >= 0 {
        if let Some(space) = volume_features::available_space(class, answer, answer.len()) {
            return Some(space);
        }
    }
    let full = query_volume(handle, FILE_FS_FULL_SIZE_INFORMATION, 32);
    if full.status < 0 {
        return None;
    }
    volume_features::available_space(FILE_FS_FULL_SIZE_INFORMATION, &full.bytes, full.information)
}

stackable_hooks::hook! {
    unsafe fn NtQueryVolumeInformationFile(
        FileHandle: HANDLE,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FsInformation: *mut core::ffi::c_void,
        Length: u32,
        FsInformationClass: u32
    ) -> NTSTATUS => agentharborfs_NtQueryVolumeInformationFile {
        let status = stackable_hooks::call_next!(FileHandle, IoStatusBlock, FsInformation, Length, FsInformationClass);
        let Some(kind) = volume_features::volume_class_answer(FsInformationClass) else {
            return status;
        };
        let answered = status >= 0 || status == STATUS_BUFFER_OVERFLOW;
        if !(answered || serving_volume_declined(status)) || FsInformation.is_null() || IoStatusBlock.is_null() {
            return status;
        }
        let identities = super::redirected_drive_identities();
        if identities.is_empty() {
            return status;
        }
        // What the kernel wrote into the caller's buffer: the serving
        // volume's answer, read for its device type and available space
        // before it is replaced and zeroed beyond the host's.
        let written = if answered {
            // SAFETY: the kernel just wrote the caller's status block.
            (unsafe { (*IoStatusBlock).Information }).min(Length as usize)
        } else {
            0
        };
        // SAFETY: the kernel wrote `written` bytes of the caller's buffer.
        let serving = unsafe { std::slice::from_raw_parts(FsInformation as *const u8, written) };
        let Some(letter) = redirected_letter_of_handle(FileHandle, identities, FsInformationClass, serving, status) else {
            return status;
        };
        let Some(identity) = identities.iter().find(|i| i.drive_letter == letter) else {
            return status;
        };
        let store = match kind {
            VolumeClassAnswer::HostWithStoreSpace => store_space(FileHandle, FsInformationClass, serving, status),
            VolumeClassAnswer::Host => None,
        };
        let Some(mut host) = host_answer_for(letter, &identity.nt_form, FsInformationClass, Length, kind) else {
            return status;
        };
        let returned = host.information;
        if host.status >= 0 || host.status == STATUS_BUFFER_OVERFLOW {
            volume_features::restrict_host_answer(FsInformationClass, &mut host.bytes, returned);
            if let Some(store) = store {
                volume_features::clamp_available_space(FsInformationClass, &mut host.bytes, returned, store);
            }
        }
        // SAFETY: `returned` <= `Length` bytes of the caller's buffer, which
        // the kernel accepted for this call; the zeroed tail stays within
        // what the kernel itself wrote.
        unsafe {
            let out = FsInformation as *mut u8;
            std::ptr::copy_nonoverlapping(host.bytes.as_ptr(), out, returned);
            if written > returned {
                std::ptr::write_bytes(out.add(returned), 0, written - returned);
            }
            (*IoStatusBlock).StatusOrPointer = host.status as isize as usize;
            (*IoStatusBlock).Information = returned;
        }
        log_hook_str(
            "NtQueryVolumeInformationFile",
            Some(&format!("{letter}: class={FsInformationClass}")),
            Some(&identity.nt_form),
            "redirected-drive-host-volume",
            if host.status >= 0 { Outcome::Ok } else { Outcome::Error(host.status as u32) },
        );
        host.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views() -> Vec<(String, char)> {
        vec![
            (r"\branches\0000000000000007@C".to_string(), 'C'),
            (r"\branches\0000000000000007".to_string(), 'D'),
        ]
    }

    fn hosts() -> Vec<(String, char)> {
        vec![
            (r"\Device\HarddiskVolume5".to_string(), 'C'),
            (r"\Device\HarddiskVolume7".to_string(), 'D'),
        ]
    }

    #[test]
    fn a_link_target_names_its_branch_view() {
        assert_eq!(
            branch_view_of_target(
                r"\Device\HarddiskVolume5\Users\u\AppData\Local\AgentHarbor\m\branches\0000000000000007@C"
            )
            .as_deref(),
            Some(r"\branches\0000000000000007@C")
        );
        assert_eq!(
            branch_view_of_target(r"\Device\HarddiskVolume5\m\Branches\0000000000000007\")
                .as_deref(),
            Some(r"\branches\0000000000000007")
        );
        // The host's own device (no redirect), and any other directory.
        assert_eq!(branch_view_of_target(r"\Device\HarddiskVolume7"), None);
        assert_eq!(branch_view_of_target(r"\Device\HarddiskVolume5\ws\a"), None);
    }

    #[test]
    fn a_branch_view_names_its_letter_by_whole_components() {
        let (v, h) = (views(), hosts());
        assert_eq!(
            letter_of_object_name(
                r"\Device\Volume{aa}\branches\0000000000000007\src\a.c",
                &v,
                &h
            ),
            Some('D')
        );
        assert_eq!(
            letter_of_object_name(
                r"\Device\Volume{aa}\branches\0000000000000007@C\Users\x",
                &v,
                &h
            ),
            Some('C'),
            "the `@C` view is not the workspace's view"
        );
        assert_eq!(
            letter_of_object_name(r"\Device\Volume{aa}\branches\0000000000000007", &v, &h),
            Some('D'),
            "the view's root itself"
        );
        assert_eq!(
            letter_of_object_name(r"\DEVICE\volume{AA}\Branches\0000000000000007@c\x", &v, &h),
            Some('C'),
            "object names compare case-insensitively"
        );
        assert_eq!(
            letter_of_object_name(r"\Device\Volume{aa}\branches\00000000000000078\x", &v, &h),
            None,
            "another branch whose id merely starts the same"
        );
    }

    #[test]
    fn an_object_under_a_branch_view_is_that_path_on_the_views_letter() {
        let v = views();
        assert_eq!(
            path_through_branch_view(
                r"\Device\Volume{aa}\branches\0000000000000007\Users\u\carve\c.txt",
                &v
            )
            .as_deref(),
            Some(r"D:\Users\u\carve\c.txt")
        );
        assert_eq!(
            path_through_branch_view(
                r"\Device\Volume{aa}\branches\0000000000000007@C\Tools\x",
                &v
            )
            .as_deref(),
            Some(r"C:\Tools\x"),
            "the `@C` view is C:, not the workspace's drive"
        );
        assert_eq!(
            path_through_branch_view(r"\Device\Volume{aa}\branches\0000000000000007", &v)
                .as_deref(),
            Some(r"D:\"),
            "the view's root is the drive's root"
        );
        assert_eq!(
            path_through_branch_view(
                r"\DEVICE\VOLUME{AA}\Branches\0000000000000007@c\Mixed\Case.TXT",
                &v
            )
            .as_deref(),
            Some(r"C:\Mixed\Case.TXT"),
            "the view compares case-insensitively; the rest keeps its spelling"
        );
        assert_eq!(
            path_through_branch_view(r"\Device\HarddiskVolume5\m\branches\0000000000000007\a", &v)
                .as_deref(),
            Some(r"D:\a"),
            "a volume mounted on a directory carries the host's name in front"
        );
        // Not under a view: a host volume, another branch, a pipe.
        for name in [
            r"\Device\HarddiskVolume5\Users\u\carve\c.txt",
            r"\Device\Volume{aa}\branches\00000000000000078\x",
            r"\Device\Volume{aa}\branches\0000000000000008\x",
            r"\Device\NamedPipe\x",
        ] {
            assert_eq!(path_through_branch_view(name, &v), None, "{name}");
        }
        let empty = vec![(String::new(), 'Z')];
        assert_eq!(path_through_branch_view(r"\x", &empty), None);
    }

    #[test]
    fn a_view_reached_through_a_host_volume_is_the_views_letter() {
        // A WinFsp volume mounted on a directory can carry the host
        // volume's name in front of the view's.
        assert_eq!(
            letter_of_object_name(
                r"\Device\HarddiskVolume5\m\branches\0000000000000007\a",
                &views(),
                &hosts()
            ),
            Some('D')
        );
    }

    #[test]
    fn a_host_volume_names_its_letter_and_no_other() {
        let (v, h) = (views(), hosts());
        assert_eq!(
            letter_of_object_name(r"\Device\HarddiskVolume5\Windows\notepad.exe", &v, &h),
            Some('C')
        );
        assert_eq!(
            letter_of_object_name(r"\Device\HarddiskVolume5", &v, &h),
            Some('C')
        );
        assert_eq!(
            letter_of_object_name(r"\Device\HarddiskVolume50\x", &v, &h),
            None,
            "another volume whose name merely starts the same"
        );
        assert_eq!(
            letter_of_object_name(r"\Device\HarddiskVolume3\x", &v, &h),
            None
        );
        assert_eq!(
            letter_of_object_name(r"\Device\Volume{aa}\branches\0000000000000008\x", &v, &h),
            None
        );
        assert_eq!(letter_of_object_name(r"\Device\NamedPipe\x", &v, &h), None);
        // An empty entry (a malformed identity) matches nothing.
        let empty = vec![(String::new(), 'Z')];
        assert_eq!(letter_of_object_name(r"\x", &empty, &empty), None);
    }

    #[test]
    fn only_disk_volumes_are_asked_for_an_object_name() {
        // Disk, disk file system, virtual disk.
        for device_type in [0x07, 0x08, 0x24] {
            assert!(is_disk_device_type(device_type), "{device_type:#x}");
        }
        // Named pipe, console, null, network file system, mailslot.
        for device_type in [0x11, 0x50, 0x15, 0x14, 0x0c] {
            assert!(!is_disk_device_type(device_type), "{device_type:#x}");
        }
    }

    #[test]
    fn only_a_declining_volume_is_answered_from_the_host() {
        for status in [
            STATUS_INVALID_DEVICE_REQUEST,
            STATUS_NOT_IMPLEMENTED,
            STATUS_NOT_SUPPORTED,
            STATUS_INVALID_PARAMETER,
            STATUS_INVALID_INFO_CLASS,
        ] {
            assert!(serving_volume_declined(status), "{status:#x}");
        }
        // Invalid handle, access denied, short buffer, misalignment: the
        // call's own failure.
        for status in [
            0xC000_0008_u32 as i32,
            0xC000_0022_u32 as i32,
            0xC000_0004_u32 as i32,
            0x8000_0002_u32 as i32,
        ] {
            assert!(!serving_volume_declined(status), "{status:#x}");
        }
    }
}
