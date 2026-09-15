// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows per-process DOS device-map primitives.
//!
//! Windows resolves DOS drive letters (`D:`) through an NT object-manager
//! directory called the **process device map**. The sandbox launcher creates a
//! private one per session and binds it to the child it launches; this crate
//! owns the two operations that both the launcher and the sandboxed processes
//! themselves need, so the NT contract lives in exactly one place.
//!
//! # The OS constraint this crate exists to work around
//!
//! **A device map installed with `NtSetInformationProcess(ProcessDeviceMap)`
//! applies to that one process and is NOT inherited by its children.** Quoting
//! the reference description of the mechanism (James Forshaw, Google Project
//! Zero, "Windows Drivers are True'ly Tricky",
//! <https://projectzero.google/2015/10/windows-drivers-are-truely-tricky.html>):
//!
//! > Windows 2000 introduced the concept of a per-process DosDevices
//! > directory. This can be specified by calling the system call
//! > NtSetInformationProcess with the ProcessDeviceMap information class
//! > passing the handle to a new object directory. […] **This is only used when
//! > the lookup is occurring within the same process, no other process on the
//! > system see the new DosDevices map.**
//!
//! Measured on Windows 11 26200 (both by binding a suspended child and by
//! binding the calling process and then spawning): the bound process resolves
//! the private drive letter, and its children — which start and run normally —
//! do not see the letter at all. So a sandbox that binds only the process it
//! launches covers the shell and nothing the shell runs.
//!
//! The tree-wide mechanism Windows *does* have is the per-logon-session
//! DosDevices directory (`\Sessions\0\DosDevices\<logon-id>`), which comes from
//! the token and therefore reaches every process using that token. Creating a
//! fresh logon session needs credentials or `SeTcbPrivilege`, which an
//! unelevated sandbox does not have (see
//! `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §10), and mutating
//! the *operator's own* session directory would change their machine's drive
//! letters. Neither is acceptable.
//!
//! What remains — and what [`bind_current_process_to_device_map`] implements —
//! is for each process in the sandbox to bind the already-created private
//! directory to itself. The AgentHarborFS interpose shim, which Detours
//! propagates into every descendant, does this from its DLL entry point, i.e.
//! before any of the process's own code runs. That is race-free in a way that
//! re-binding from the outside (on a job-object new-process notification) can
//! never be: by the time an external watcher learns a process exists, it has
//! already run.
//!
//! # Why there is no shadow directory
//!
//! A private device-map directory does **not** need — and cannot have — a
//! shadow directory to keep the other drive letters working:
//!
//! * The object manager already falls back to the global DOS device directory
//!   on a miss. Same source: *"On Windows 2000 this just replaces the ??
//!   directory lookup entirely, however on XP and above the fallback to
//!   GLOBAL?? still occurs."* Measured: a process whose private device map
//!   contains a single letter still resolves `C:` normally, spawns processes
//!   from `C:\Windows\System32`, and writes to `C:` paths.
//! * A directory created *with* a shadow (`NtCreateDirectoryObjectEx`) is
//!   rejected as a device map: `NtSetInformationProcess(ProcessDeviceMap)`
//!   returns `STATUS_INVALID_PARAMETER` (`0xC000000D`). Measured with both
//!   `\??` (the session DosDevices directory) and `\GLOBAL??` as the shadow.
//!
//! That fallback is also the mechanism behind a past incident in this
//! repository, and the reason [`object_name`] exists: opening `<private
//! dir>\D:` while the private directory has no `D:` entry does not fail, it
//! transparently returns a handle to `\GLOBAL??\D:` — the operator's real
//! drive. Passing that handle to `NtMakeTemporaryObject` deletes the host's
//! drive letter machine-wide. Any code that destroys a drive symlink must
//! first prove, via [`object_name`], that the object it is about to destroy
//! actually lives under the private directory.
//!
//! # NT API references
//!
//! * `NtSetInformationProcess`:
//!   <https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntsetinformationprocess>
//! * `NtQueryObject` / `OBJECT_NAME_INFORMATION`:
//!   <https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntqueryobject>
//! * `OBJECT_ATTRIBUTES` / `UNICODE_STRING`:
//!   <https://learn.microsoft.com/windows/win32/api/ntdef/ns-ntdef-_object_attributes>

#![cfg(windows)]

use std::ffi::c_void;

/// Environment variable through which the sandbox launcher hands the private
/// device-map directory's NT object path (e.g. `\??\ah-sandbox-<session-id>`)
/// to the processes running inside the sandbox.
///
/// The launcher sets it on the child's environment block; it is inherited by
/// every descendant, which is what lets each of them re-bind the map to itself
/// (see the module docs for why re-binding is necessary at all).
///
/// The named objects are kept alive by handles the *launcher* holds for the
/// lifetime of the sandbox, so a sandboxed process only ever needs to open the
/// directory — it must never create or delete anything in it.
pub const ENV_DEVICE_MAP_DIRECTORY: &str = "AGENTHARBORFS_DEVICE_MAP_DIRECTORY";

/// Environment variable through which the sandbox launcher hands the
/// **pre-redirect volume identity** of every drive letter it re-points, so a
/// process inside the sandbox can still answer "which volume is this drive?"
/// the way it would outside.
///
/// # Why this has to come from the launcher
///
/// Redirecting a drive letter makes that letter stop naming a volume root:
/// `GetVolumeNameForVolumeMountPointW("D:\\")` fails once `D:` points at a
/// directory inside another volume. Measured inside a sandbox on Windows 11
/// 26200 — `mountvol D: /L` (which is a thin wrapper over that API) reports
/// *"Incorrect function."*, while `mountvol C: /L` on the un-redirected drive
/// returns `\\?\Volume{…}\` normally.
///
/// There is no in-process way back: the query resolves through the caller's
/// own device map, which is precisely the thing that has been replaced. The
/// launcher, by contrast, runs *before* and *outside* the redirect, so it can
/// resolve the real identity once and publish it.
///
/// The consumer is the AgentHarborFS interpose shim's
/// `GetFinalPathNameByHandleW` hook, which must report
/// `VOLUME_NAME_GUID` / `VOLUME_NAME_NT` forms of a workspace path in the
/// **workspace-side** spelling (the same reason it reports the DOS form as
/// `\\?\D:\…` rather than the branch's backing path). Without this it fails
/// those two forms with `ERROR_GEN_FAILURE`.
///
/// # Format
///
/// Semicolon-separated records, one per redirected drive:
///
/// ```text
/// D:=\\?\Volume{5a3c…}|\Device\HarddiskVolume3;E:=\\?\Volume{9f21…}|\Device\HarddiskVolume7
/// ```
///
/// Semicolon and `|` are used as separators (not `:` or `,`) because a DOS
/// drive spec contains a colon and NT object paths contain backslashes;
/// neither separator can appear in a volume GUID name or an NT device path.
/// See [`format_drive_volume_identities`] and [`parse_drive_volume_identities`]
/// for the single encoder/decoder pair both sides share.
pub const ENV_DRIVE_VOLUME_IDENTITIES: &str = "AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES";

/// The pre-redirect identity of one DOS drive letter, in the two forms
/// `GetFinalPathNameByHandleW` can be asked for besides the DOS one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveVolumeIdentity {
    /// Uppercase drive letter, without the colon (e.g. `'D'`).
    pub drive_letter: char,
    /// Volume-GUID form **without** a trailing backslash, e.g.
    /// `\\?\Volume{5a3c…}`.
    pub guid_form: String,
    /// NT device path, e.g. `\Device\HarddiskVolume3`.
    pub nt_form: String,
}

/// Encode drive volume identities for [`ENV_DRIVE_VOLUME_IDENTITIES`].
///
/// Records whose GUID or NT form is empty are skipped rather than emitted
/// half-populated: a consumer that reads a blank form would substitute it
/// into a path and produce a name that resolves to something unintended.
pub fn format_drive_volume_identities(identities: &[DriveVolumeIdentity]) -> String {
    identities
        .iter()
        .filter(|i| !i.guid_form.is_empty() && !i.nt_form.is_empty())
        .map(|i| {
            format!(
                "{}:={}|{}",
                i.drive_letter.to_ascii_uppercase(),
                i.guid_form,
                i.nt_form
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Decode [`ENV_DRIVE_VOLUME_IDENTITIES`].
///
/// Malformed records are skipped, never guessed at: this value crosses a
/// trust-irrelevant but correctness-critical boundary (the shim substitutes
/// the forms into paths it hands back to the application), so a record that
/// does not parse exactly is better dropped — the consumer then falls back to
/// its own kernel query and reports a clean failure if that also fails.
pub fn parse_drive_volume_identities(value: &str) -> Vec<DriveVolumeIdentity> {
    value
        .split(';')
        .filter_map(|record| {
            let (drive, forms) = record.split_once('=')?;
            let drive = drive.trim();
            // `D:` — exactly one ASCII letter followed by a colon.
            let mut chars = drive.chars();
            let letter = chars.next()?;
            if !letter.is_ascii_alphabetic() || chars.next() != Some(':') || chars.next().is_some()
            {
                return None;
            }
            let (guid_form, nt_form) = forms.split_once('|')?;
            if guid_form.is_empty() || nt_form.is_empty() {
                return None;
            }
            Some(DriveVolumeIdentity {
                drive_letter: letter.to_ascii_uppercase(),
                guid_form: guid_form.to_string(),
                nt_form: nt_form.to_string(),
            })
        })
        .collect()
}

/// `PROCESSINFOCLASS::ProcessDeviceMap`.
///
/// Undocumented-but-stable information class; value 23 has been fixed since
/// Windows 2000. See <https://ntdoc.m417z.com/processinfoclass>.
pub const PROCESS_DEVICE_MAP: u32 = 23;

/// `DIRECTORY_TRAVERSE` — the only right
/// `NtSetInformationProcess(ProcessDeviceMap)` requires on the directory
/// handle ("When setting the per-process using NtSetInformationProcess we only
/// need a handle with DIRECTORY_TRAVERSE permissions", Project Zero, above).
///
/// Requesting exactly this and nothing more is deliberate: a sandboxed process
/// must not receive `DIRECTORY_CREATE_OBJECT` on the map, or it could install
/// its own drive-letter symlinks and redirect itself back out of the overlay.
pub const DIRECTORY_TRAVERSE: u32 = 0x0002;

/// `DIRECTORY_QUERY`.
pub const DIRECTORY_QUERY: u32 = 0x0001;

/// `DIRECTORY_CREATE_OBJECT`.
pub const DIRECTORY_CREATE_OBJECT: u32 = 0x0004;

/// `OBJ_CASE_INSENSITIVE` — DOS drive letters are matched case-insensitively.
pub const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;

/// `OBJ_OPENIF` — open the object if it already exists instead of failing the
/// create with `STATUS_OBJECT_NAME_COLLISION`.
pub const OBJ_OPENIF: u32 = 0x0000_0080;

/// `ObjectNameInformation` for [`NtQueryObject`].
pub const OBJECT_NAME_INFORMATION: u32 = 1;

/// A raw NT handle. `*mut c_void` rather than `windows_sys::HANDLE` so this
/// crate stays dependency-free; the two are the same type.
pub type Handle = *mut c_void;

/// `NTSTATUS`.
pub type NtStatus = i32;

/// A failed NT call, naming the operation so the failure is attributable
/// without a backtrace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtError {
    /// The NT entry point that failed, e.g.
    /// `"NtSetInformationProcess(ProcessDeviceMap)"`.
    pub operation: &'static str,
    /// The raw `NTSTATUS`, as unsigned so it prints in the conventional
    /// `0xC000000D` form.
    pub status: u32,
}

impl std::fmt::Display for NtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} failed with NTSTATUS 0x{:08x}",
            self.operation, self.status
        )
    }
}

impl std::error::Error for NtError {}

/// `UNICODE_STRING`.
#[repr(C)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *mut u16,
}

/// `OBJECT_ATTRIBUTES`.
#[repr(C)]
pub struct ObjectAttributes {
    pub length: u32,
    pub root_directory: Handle,
    pub object_name: *mut UnicodeString,
    pub attributes: u32,
    pub security_descriptor: *mut c_void,
    pub security_quality_of_service: *mut c_void,
}

/// `PROCESS_DEVICEMAP_INFORMATION` in its *set* shape: a single directory
/// handle. (The *query* shape is a larger union; we never query.)
#[repr(C)]
pub struct ProcessDeviceMapInformation {
    pub directory_handle: Handle,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub fn NtOpenDirectoryObject(
        directory_handle: *mut Handle,
        desired_access: u32,
        object_attributes: *mut ObjectAttributes,
    ) -> NtStatus;
    pub fn NtSetInformationProcess(
        process_handle: Handle,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
    ) -> NtStatus;
    pub fn NtQueryObject(
        handle: Handle,
        object_information_class: u32,
        object_information: *mut c_void,
        object_information_length: u32,
        return_length: *mut u32,
    ) -> NtStatus;
    pub fn NtClose(handle: Handle) -> NtStatus;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
}

/// An owned UTF-16 buffer plus the `UNICODE_STRING` that points into it.
///
/// The `UNICODE_STRING` must not outlive the buffer, and the buffer must not
/// move, which is why the two travel together and the pointer is refreshed on
/// every hand-out.
pub struct WideString {
    units: Vec<u16>,
    unicode: UnicodeString,
}

impl WideString {
    /// Build a `UNICODE_STRING`-backed copy of `value`.
    ///
    /// Rejects interior NULs (which would truncate the name the kernel sees)
    /// and names longer than `u16::MAX` bytes (which `UNICODE_STRING` cannot
    /// describe).
    pub fn new(value: &str) -> Result<Self, NtError> {
        // STATUS_OBJECT_NAME_INVALID: the caller handed us something that is
        // not a representable NT object name. Reported as an NT status rather
        // than a bespoke error so callers have one failure shape to handle.
        const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
        let invalid = || NtError {
            operation: "WideString::new(NT object name)",
            status: STATUS_OBJECT_NAME_INVALID,
        };
        if value.contains('\0') {
            return Err(invalid());
        }
        let mut units: Vec<u16> = value.encode_utf16().collect();
        let byte_len = units.len().checked_mul(2).ok_or_else(invalid)?;
        let length = u16::try_from(byte_len).map_err(|_| invalid())?;
        units.push(0);
        let maximum_length = u16::try_from(units.len() * 2).map_err(|_| invalid())?;
        let unicode = UnicodeString {
            length,
            maximum_length,
            buffer: units.as_mut_ptr(),
        };
        Ok(Self { units, unicode })
    }

    /// Hand out the `UNICODE_STRING`, refreshing its buffer pointer first so a
    /// move of `self` between construction and use cannot leave it dangling.
    pub fn as_unicode_string_mut(&mut self) -> *mut UnicodeString {
        self.unicode.buffer = self.units.as_mut_ptr();
        &mut self.unicode
    }
}

/// Build an `OBJECT_ATTRIBUTES` for `name` under `root_directory`.
pub fn object_attributes(
    root_directory: Handle,
    name: &mut WideString,
    attributes: u32,
) -> ObjectAttributes {
    ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory,
        object_name: name.as_unicode_string_mut(),
        attributes,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    }
}

/// Map an `NTSTATUS` to a `Result`.
///
/// NT treats every non-negative status as success — including *informational*
/// ones such as `STATUS_OBJECT_NAME_EXISTS` (`0x40000000`) — so the test is
/// `status >= 0`, never `status == STATUS_SUCCESS`.
pub fn nt_result(status: NtStatus, operation: &'static str) -> Result<(), NtError> {
    if status >= 0 {
        Ok(())
    } else {
        Err(NtError {
            operation,
            status: status as u32,
        })
    }
}

/// Bind the already-existing private device map at `nt_directory` to the
/// **calling** process.
///
/// This is the operation each sandboxed process performs on itself, because
/// `ProcessDeviceMap` is not inherited (see the module docs). It only ever
/// *opens* the directory — with `DIRECTORY_TRAVERSE` alone — so a sandboxed
/// process cannot create, replace or delete anything in the map. If the
/// directory does not exist the call fails; it never creates one, because a
/// freshly created empty map would silently redirect nothing while reporting
/// success.
///
/// # Loader-lock safety
///
/// Callable from a DLL entry point: the only kernel calls are ntdll syscall
/// stubs (`NtOpenDirectoryObject`, `NtSetInformationProcess`, `NtClose`) plus
/// one `kernel32!GetCurrentProcess`, which is a pseudo-handle read. No module
/// is loaded, no file is touched, and no lock other than the object manager's
/// own is taken.
///
/// # Object lifetime
///
/// The directory handle is closed before returning. That is correct and not an
/// oversight: `ProcessDeviceMap` takes a *reference* to the directory object,
/// so the map survives the handle. The directory's *name* stays linked because
/// the launcher holds its own handle for the lifetime of the sandbox — a
/// temporary NT object's name is unlinked when its last handle closes, so the
/// launcher's handle is what keeps this function able to find the directory at
/// all.
pub fn bind_current_process_to_device_map(nt_directory: &str) -> Result<(), NtError> {
    let mut name = WideString::new(nt_directory)?;
    let mut attrs = object_attributes(std::ptr::null_mut(), &mut name, OBJ_CASE_INSENSITIVE);
    let mut directory: Handle = std::ptr::null_mut();
    // SAFETY: `attrs` points at a live `UnicodeString` backed by `name`, both
    // of which outlive the call; `directory` is a valid out-pointer.
    let status = unsafe { NtOpenDirectoryObject(&mut directory, DIRECTORY_TRAVERSE, &mut attrs) };
    nt_result(status, "NtOpenDirectoryObject(device map)")?;
    if directory.is_null() {
        // Defensive: a success status with a NULL handle would make the
        // subsequent set silently bind the *system* device map.
        return Err(NtError {
            operation: "NtOpenDirectoryObject(device map)",
            status: 0xC000_0008, // STATUS_INVALID_HANDLE
        });
    }
    // SAFETY: `directory` is a live directory handle with DIRECTORY_TRAVERSE;
    // `GetCurrentProcess()` returns the current-process pseudo-handle, which
    // always carries full access to the caller.
    let result = unsafe {
        let mut info = ProcessDeviceMapInformation {
            directory_handle: directory,
        };
        nt_result(
            NtSetInformationProcess(
                GetCurrentProcess(),
                PROCESS_DEVICE_MAP,
                (&mut info as *mut ProcessDeviceMapInformation).cast(),
                std::mem::size_of::<ProcessDeviceMapInformation>() as u32,
            ),
            "NtSetInformationProcess(ProcessDeviceMap)",
        )
    };
    // SAFETY: `directory` is a handle we opened and have not closed.
    unsafe {
        NtClose(directory);
    }
    result
}

/// The NT prefix `\??` currently resolves to for THIS process, e.g.
/// `\Sessions\0\DosDevices\00000000-015c3c56`.
///
/// `\??` is not a real object-namespace path: the object manager rewrites it
/// per-process, to the caller's device map if it has one and to the session
/// DosDevices directory otherwise. Every consumer of a `\??`-relative name
/// therefore resolves it differently, which is a problem the moment the name
/// has to be *shared* between processes with different device maps — see
/// [`absolute_device_map_directory`].
pub fn dos_device_directory_prefix() -> Result<String, NtError> {
    // `\??`, NOT `\??\`: a trailing backslash makes the name invalid
    // (STATUS_OBJECT_NAME_INVALID). Pinned by
    // `dos_device_directory_name_must_not_have_a_trailing_backslash`.
    let mut name = WideString::new(r"\??")?;
    let mut attrs = object_attributes(std::ptr::null_mut(), &mut name, OBJ_CASE_INSENSITIVE);
    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: valid out-pointer and a live `OBJECT_ATTRIBUTES` whose name
    // buffer outlives the call.
    let status = unsafe {
        NtOpenDirectoryObject(
            &mut handle,
            DIRECTORY_QUERY | DIRECTORY_TRAVERSE,
            &mut attrs,
        )
    };
    nt_result(status, r"NtOpenDirectoryObject(\??)")?;
    // SAFETY: `handle` came from the successful open above and is still
    // open; we close it immediately after.
    let resolved = unsafe { object_name(handle) };
    // SAFETY: `handle` came from the successful open above.
    unsafe {
        NtClose(handle);
    }
    resolved
}

/// Rewrite a `\??`-relative device-map directory path into its absolute
/// object-namespace path, so it means the same thing in every process.
///
/// # Why this is necessary
///
/// The launcher creates its private directory as `\??\ah-sandbox-<id>`, which
/// lands in the launcher's session DosDevices directory. Handing that *string*
/// to a sandboxed process does not work reliably, because `\??` is resolved
/// against the **reader's** device map:
///
/// * a process that has not yet bound a private map resolves `\??` to the
///   session DosDevices directory and finds the entry — fine;
/// * a process that IS already bound (the top-level child, which the launcher
///   binds directly) resolves `\??` to its own private map, which contains
///   only drive-letter symlinks, and gets `STATUS_OBJECT_NAME_NOT_FOUND`.
///
/// The second case was observed: the top-level child's bind failed with
/// `0xC0000034` while its descendants' binds succeeded. Harmless in effect —
/// that process was already bound — but it emitted an isolation-failure
/// warning on every single sandbox launch, which is the fastest way to teach
/// an operator to ignore the warning that matters.
///
/// Resolving to the absolute path removes the ambiguity: `\Sessions\0\
/// DosDevices\<logon-id>\ah-sandbox-<id>` names one object, from any process,
/// bound or not.
///
/// # On exposing the absolute path to sandboxed processes
///
/// This does not weaken anything. The directory is created with the
/// launcher's default DACL, i.e. owned by the same user the sandbox runs as,
/// so a sandboxed process could already reach and modify it — via `\??` while
/// unbound, if nothing else. The per-process device map is explicitly not a
/// boundary against the sandboxed user's own code: in interpose mode it is
/// belt-and-suspenders behind the shim's hook coverage
/// (`specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.8) and in
/// WinFsp mode the enforcement is the kernel mount. What this function
/// protects is *correctness of the shared name*, not confidentiality of it.
///
/// Paths that are already absolute are returned unchanged.
pub fn absolute_device_map_directory(nt_path: &str) -> Result<String, NtError> {
    const DOS_PREFIX: &str = r"\??\";
    match nt_path.strip_prefix(DOS_PREFIX) {
        Some(leaf) => Ok(format!("{}\\{leaf}", dos_device_directory_prefix()?)),
        None => Ok(nt_path.to_string()),
    }
}

/// Return an NT object's own fully-qualified name, e.g. `\GLOBAL??\D:` or
/// `\Sessions\0\DosDevices\00000000-015c3c56\ah-sandbox-<id>`.
///
/// This is the only way to tell where a handle obtained through the object
/// manager's global-DOS fallback actually points — see the module docs for why
/// that matters before destroying a drive symlink.
///
/// # Safety
///
/// `handle` must be a live NT handle owned by the caller and must remain open
/// for the duration of the call. The kernel dereferences it; passing a closed,
/// forged or already-reused handle is undefined behaviour on the kernel side
/// and no amount of validation here can make it safe.
pub unsafe fn object_name(handle: Handle) -> Result<String, NtError> {
    // `OBJECT_NAME_INFORMATION` is a `UNICODE_STRING` header followed by the
    // characters the kernel writes after it. 2 KiB comfortably exceeds any NT
    // object path we deal with (`\Sessions\0\DosDevices\<luid>\<name>`).
    let mut buffer = vec![0u8; 2048];
    let mut returned: u32 = 0;
    // SAFETY: `buffer` is 2048 writable bytes and the length we pass matches.
    let status = unsafe {
        NtQueryObject(
            handle,
            OBJECT_NAME_INFORMATION,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut returned,
        )
    };
    nt_result(status, "NtQueryObject(ObjectNameInformation)")?;

    // `OBJECT_NAME_INFORMATION` is a single `UNICODE_STRING`, and the kernel
    // points its `Buffer` at the characters it wrote *after* the struct, in
    // this same allocation. Follow that pointer rather than computing an
    // offset by hand.
    //
    // Computing the offset by hand is exactly how this decoder was wrong
    // before: `2 * size_of::<u16>() + size_of::<usize>()` is 12 on x64, but
    // `UNICODE_STRING` is 16 bytes there — `Buffer` is pointer-aligned, so
    // there are 4 bytes of padding after `MaximumLength`. The decode
    // therefore started 4 bytes early and ended 4 bytes early, prefixing
    // every name with two junk UTF-16 units and truncating two real ones
    // (`\Sessions\0\DosDevices\00000000-015c3c56` came back as
    // `"\u{140}\0\\Sessions\\0\\DosDevices\\00000000-015c3c"`).
    //
    // That was not cosmetic. The only consumer is the guard that refuses to
    // destroy a drive-letter symlink which resolved, through the object
    // manager's global-DOS fallback, to the operator's real drive — and that
    // guard worked by prefix-matching the decoded name. With junk on the
    // front, `\GLOBAL??\D:` never matched, so the guard could never fire:
    // the protection against deleting the host's `D:` machine-wide was
    // inoperative. A wrong answer here is worse than an error, which is why
    // every step below fails closed rather than salvaging what it can.
    let header: UnicodeString =
        // SAFETY: `buffer` is at least `size_of::<UnicodeString>()` bytes
        // (2048) and the kernel reported success, so it wrote the struct.
        // `read_unaligned` because `Vec<u8>`'s allocation carries no
        // alignment guarantee for a pointer-containing struct.
        unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<UnicodeString>()) };
    let length = header.length as usize;
    if length == 0 {
        return Ok(String::new());
    }
    let truncated = NtError {
        // The name did not fit the probe buffer, so we cannot prove anything
        // about it. Fail closed rather than returning a truncated name a
        // caller might compare against a prefix.
        operation: "NtQueryObject(ObjectNameInformation): name outside the probe buffer",
        status: 0xC000_0023, // STATUS_BUFFER_TOO_SMALL
    };
    // The kernel is trusted, but a pointer read is not something to take on
    // trust: confirm the reported range lies wholly inside our own
    // allocation before dereferencing it.
    let base = buffer.as_ptr() as usize;
    let start = header.buffer as usize;
    let end = start.checked_add(length).ok_or_else(|| truncated.clone())?;
    if header.buffer.is_null() || start < base || end > base + buffer.len() {
        return Err(truncated);
    }
    // SAFETY: `header.buffer` was just proven to point at `length` bytes
    // inside `buffer`, which is still alive. `length` is a byte count, so the
    // UTF-16 unit count is half of it; odd lengths cannot occur for a
    // `UNICODE_STRING` but integer division is the safe rounding either way.
    let wide = unsafe { std::slice::from_raw_parts(header.buffer, length / 2) };
    Ok(String::from_utf16_lossy(wide))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The information class and access mask are an ABI contract with ntdll;
    /// they are also duplicated in prose in
    /// `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md`. Pin them so a
    /// refactor cannot quietly change which class gets set.
    #[test]
    fn nt_contract_constants_are_pinned() {
        assert_eq!(PROCESS_DEVICE_MAP, 23);
        assert_eq!(DIRECTORY_TRAVERSE, 0x0002);
        assert_eq!(OBJECT_NAME_INFORMATION, 1);
    }

    #[test]
    fn wide_string_rejects_interior_nul() {
        assert!(WideString::new("bad\0name").is_err());
        assert!(WideString::new(r"\??\ah-sandbox-abc").is_ok());
    }

    #[test]
    fn wide_string_length_excludes_the_terminator() {
        let mut s = WideString::new("ab").expect("short name");
        let us = s.as_unicode_string_mut();
        // SAFETY: `us` points into `s`, which is still alive.
        let us = unsafe { &*us };
        assert_eq!(us.length, 4, "Length counts BYTES of content, not chars");
        assert_eq!(
            us.maximum_length, 6,
            "MaximumLength must include the NUL terminator"
        );
    }

    /// Informational statuses are successes. A `== STATUS_SUCCESS` test here
    /// would reject `STATUS_OBJECT_NAME_EXISTS` and send create-or-open
    /// callers down a bogus error path.
    #[test]
    fn informational_statuses_are_success() {
        assert!(nt_result(0, "op").is_ok());
        assert!(nt_result(0x4000_0000u32 as i32, "op").is_ok());
        let err = nt_result(0xC000_000Du32 as i32, "op").expect_err("negative is failure");
        assert_eq!(err.status, 0xC000_000D);
        assert!(err.to_string().contains("0xc000000d"), "{err}");
    }

    /// Binding a directory that does not exist must fail rather than create
    /// one: an empty private device map redirects nothing while reporting
    /// success, which is exactly the silent-no-op class of bug this crate's
    /// module docs describe.
    #[test]
    fn binding_a_nonexistent_directory_fails_instead_of_creating_it() {
        let name = format!(r"\??\ah-win-device-map-absent-{}", std::process::id());
        let err = bind_current_process_to_device_map(&name)
            .expect_err("a missing device-map directory must not be silently created");
        // STATUS_OBJECT_NAME_NOT_FOUND (0xC0000034) on a normal host; accept
        // any failure so the test does not depend on host object-namespace
        // permissions, but insist that the operation is attributed.
        assert!(
            err.operation.contains("NtOpenDirectoryObject"),
            "failure must name the failing NT call; got {err}"
        );
    }

    /// The padding trap that broke [`object_name`]: `UNICODE_STRING`'s
    /// `Buffer` is pointer-aligned, so the struct is LARGER than the sum of
    /// its fields and the character data does not begin where naive field
    /// arithmetic says it does.
    ///
    /// Pinned as a test because the wrong value produced a *plausible-looking*
    /// string — merely shifted by two UTF-16 units — which is the failure mode
    /// most likely to be waved through.
    #[test]
    fn unicode_string_header_is_larger_than_the_sum_of_its_fields() {
        let naive = 2 * std::mem::size_of::<u16>() + std::mem::size_of::<usize>();
        let actual = std::mem::size_of::<UnicodeString>();
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(naive, 12);
            assert_eq!(
                actual, 16,
                "UNICODE_STRING carries 4 bytes of alignment padding between \
                 MaximumLength and Buffer on x64"
            );
        }
        assert!(
            actual >= naive,
            "field-sum arithmetic ({naive}) must never be used as the header \
             size ({actual}); follow UNICODE_STRING::Buffer instead"
        );
    }

    /// `object_name` must decode a real object's name **exactly** — no junk
    /// prefix, no truncation. The current process pseudo-handle has no name,
    /// so use a named object we can always get: the session DosDevices
    /// directory.
    ///
    /// Regression gate for the 4-byte header-offset error described on
    /// [`object_name`]. That error prefixed every decoded name with two junk
    /// UTF-16 units, which silently disabled the only consumer — the guard
    /// that prefix-matches a symlink's name to avoid deleting the operator's
    /// real drive letter. So the assertions below deliberately check the
    /// leading character and the trailing character, not just "contains".
    #[test]
    fn object_name_decodes_a_named_directory() {
        let mut name = WideString::new(r"\??").expect("session DosDevices name");
        let mut attrs = object_attributes(std::ptr::null_mut(), &mut name, OBJ_CASE_INSENSITIVE);
        let mut handle: Handle = std::ptr::null_mut();
        // SAFETY: valid out-pointer and a live OBJECT_ATTRIBUTES.
        let status = unsafe {
            NtOpenDirectoryObject(
                &mut handle,
                DIRECTORY_QUERY | DIRECTORY_TRAVERSE,
                &mut attrs,
            )
        };
        nt_result(status, "NtOpenDirectoryObject").expect(
            r"\?? (the session DOS device directory) must be openable; note that \??\ \
              WITH a trailing backslash is STATUS_OBJECT_NAME_INVALID",
        );
        // SAFETY: `handle` came from the successful open above.
        let decoded = unsafe { object_name(handle) }.expect("decode object name");
        // SAFETY: handle came from the successful open above.
        unsafe {
            NtClose(handle);
        }
        let upper = decoded.to_uppercase();
        // Leading character: a 4-byte-early decode puts junk here, and this
        // is precisely what a prefix-matching consumer trips over.
        assert!(
            decoded.starts_with('\\'),
            "every NT object name is rooted at the object namespace and so \
             begins with a backslash. A name that does not is a DECODE bug, \
             not an unusual object: it means the UNICODE_STRING header size \
             was miscomputed and the string starts inside the header. Got \
             {decoded:?}"
        );
        assert!(
            upper.starts_with(r"\SESSIONS\") || upper == r"\GLOBAL??",
            r"expected \?? to resolve to a session DosDevices directory (or \GLOBAL?? \
              in session 0 service contexts); got {decoded:?}"
        );
        // Trailing character: the same off-by-4 truncated the tail. A session
        // DosDevices directory is named for the logon LUID, so the last
        // component is `<8 hex>-<8 hex>` and the final character is hex.
        if upper.starts_with(r"\SESSIONS\") {
            let last = decoded.chars().next_back().expect("non-empty name");
            assert!(
                last.is_ascii_hexdigit(),
                "the session DosDevices directory is named \
                 <8 hex>-<8 hex> after the logon LUID, so the decoded name \
                 must not be truncated mid-identifier; got {decoded:?}"
            );
        }
    }

    /// Regression guard for the exact spelling that made the launcher's shadow
    /// directory silently unavailable for the feature's whole lifetime: `\??\`
    /// with a trailing backslash is not a valid NT object name.
    ///
    /// This is not a hypothetical — `open_global_dos_namespace()` in the
    /// launcher used that spelling, so it returned `None` on every call and
    /// every private device map was created unshadowed. (Which turned out to
    /// be the only configuration that works at all; see the module docs.)
    #[test]
    fn dos_device_directory_name_must_not_have_a_trailing_backslash() {
        const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
        for (candidate, expect_ok) in [(r"\??", true), (r"\??\", false), (r"\GLOBAL??", true)] {
            let mut name = WideString::new(candidate).expect("name");
            let mut attrs =
                object_attributes(std::ptr::null_mut(), &mut name, OBJ_CASE_INSENSITIVE);
            let mut handle: Handle = std::ptr::null_mut();
            // SAFETY: valid out-pointer and a live OBJECT_ATTRIBUTES.
            let status =
                unsafe { NtOpenDirectoryObject(&mut handle, DIRECTORY_TRAVERSE, &mut attrs) };
            if expect_ok {
                nt_result(status, "NtOpenDirectoryObject")
                    .unwrap_or_else(|err| panic!("{candidate} must be openable: {err}"));
                // SAFETY: handle came from a successful open.
                unsafe {
                    NtClose(handle);
                }
            } else {
                let err = nt_result(status, "NtOpenDirectoryObject")
                    .expect_err(&format!("{candidate} must NOT be openable"));
                assert_eq!(
                    err.status, STATUS_OBJECT_NAME_INVALID,
                    "{candidate} must fail with STATUS_OBJECT_NAME_INVALID, not {err}"
                );
            }
        }
    }

    fn identity(letter: char, guid: &str, nt: &str) -> DriveVolumeIdentity {
        DriveVolumeIdentity {
            drive_letter: letter,
            guid_form: guid.to_string(),
            nt_form: nt.to_string(),
        }
    }

    /// The encoder and decoder are one contract crossing a process
    /// boundary; a round-trip is the property that matters.
    #[test]
    fn drive_volume_identities_round_trip() {
        let input = vec![
            identity(
                'D',
                r"\\?\Volume{5a3c1f22-0000-0000-0000-100000000000}",
                r"\Device\HarddiskVolume3",
            ),
            identity(
                'E',
                r"\\?\Volume{9f21aa01-0000-0000-0000-200000000000}",
                r"\Device\HarddiskVolume7",
            ),
        ];
        let encoded = format_drive_volume_identities(&input);
        assert_eq!(
            encoded,
            r"D:=\\?\Volume{5a3c1f22-0000-0000-0000-100000000000}|\Device\HarddiskVolume3;E:=\\?\Volume{9f21aa01-0000-0000-0000-200000000000}|\Device\HarddiskVolume7"
        );
        assert_eq!(parse_drive_volume_identities(&encoded), input);
    }

    /// Lowercase letters normalise on the way in, because every consumer
    /// keys on an uppercase letter.
    #[test]
    fn drive_letters_normalise_to_uppercase() {
        let encoded = format_drive_volume_identities(&[identity(
            'd',
            r"\\?\Volume{1}",
            r"\Device\HarddiskVolume1",
        )]);
        assert!(encoded.starts_with("D:="), "got {encoded}");
        assert_eq!(
            parse_drive_volume_identities(r"d:=\\?\Volume{1}|\Device\HarddiskVolume1")[0]
                .drive_letter,
            'D'
        );
    }

    /// A half-populated record must never be emitted: a consumer that
    /// substituted a blank volume form into a path would produce a name
    /// resolving to something other than the intended object.
    #[test]
    fn records_missing_a_form_are_not_emitted() {
        assert_eq!(
            format_drive_volume_identities(&[
                identity('D', "", r"\Device\HarddiskVolume3"),
                identity('E', r"\\?\Volume{2}", ""),
            ]),
            ""
        );
    }

    /// And a malformed record is dropped rather than guessed at, so the
    /// consumer falls back to its own query instead of fabricating a path.
    #[test]
    fn malformed_records_are_dropped() {
        for hostile in [
            "",
            "D",
            "D:",
            "D:=",
            r"D:=\\?\Volume{1}",
            r"D:=|\Device\X",
            r"D:=\\?\Volume{1}|",
            r"DD:=\\?\Volume{1}|\Device\X",
            r"1:=\\?\Volume{1}|\Device\X",
        ] {
            assert!(
                parse_drive_volume_identities(hostile).is_empty(),
                "{hostile:?} must not decode to an identity"
            );
        }
    }

    /// One good record among broken ones still survives — the variable is
    /// written by the launcher, so a partially-resolvable set of drives
    /// must not cost the drives that did resolve.
    #[test]
    fn a_valid_record_survives_alongside_broken_ones() {
        let decoded = parse_drive_volume_identities(
            r"bogus;D:=\\?\Volume{1}|\Device\HarddiskVolume1;also-bogus",
        );
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].drive_letter, 'D');
    }
}
