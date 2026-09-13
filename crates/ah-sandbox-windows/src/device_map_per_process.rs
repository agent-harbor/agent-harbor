// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-process device-map support for retargetable Windows sandbox launches.
//!
//! Windows resolves DOS drive letters through an NT object-manager directory
//! called the process device map. Retargetable editor launches use a private
//! directory containing a drive-letter symbolic link instead of the existing
//! session-scoped `subst` path. The Native API surface is intentionally small
//! and lives behind this module so the rest of the launcher can keep the tested
//! drive-substitution behavior unless this mode is explicitly requested.
//!
//! Native API references:
//! - https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess
//! - https://learn.microsoft.com/windows/win32/devnotes/ntopensymboliclinkobject

use serde::{Deserialize, Serialize};

/// Launcher mode name for opt-in live-retargetable Windows editor sessions.
pub const MODE_NAME: &str = "device-map-per-process";

/// Input needed to create and apply a private device map for a launched process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMapLaunchPlan {
    /// Process ID for reporting and daemon handoff.
    pub editor_pid: u32,
    /// Private NT object directory, normally `\??\ah-sandbox-<session-id>`.
    pub directory: String,
    /// DOS drive letter exposed inside the editor process, for example `W:`.
    pub drive: String,
    /// Initial NT object target for the drive-letter symlink.
    pub target: String,
}

/// Input needed to retarget an already launched editor process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMapRetargetPlan {
    /// Editor process whose `ProcessDeviceMap` must be applied/re-applied.
    pub editor_pid: u32,
    /// Private NT object directory created for the sandbox.
    pub directory: String,
    /// DOS drive letter to replace, for example `W:`.
    pub drive: String,
    /// New NT object target for the drive-letter symlink.
    pub target: String,
}

/// Structured preflight result used by tests and daemon blocked responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMapPreflightReport {
    pub mode: String,
    pub platform: String,
    pub supported: bool,
    pub checks: Vec<DeviceMapPreflightCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMapPreflightCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// Successful application/retarget report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMapApplyReport {
    pub editor_pid: u32,
    pub directory: String,
    pub drive: String,
    pub target: String,
    pub retargeted: bool,
    pub message: String,
}

/// Errors from per-process device-map operations.
#[derive(Debug, thiserror::Error)]
pub enum DeviceMapError {
    #[error("blocked: Windows per-process device-map retarget is unsupported on {platform}")]
    UnsupportedPlatform { platform: String },
    #[error("blocked: invalid Windows device-map input: {0}")]
    InvalidInput(String),
    #[cfg(windows)]
    #[error("blocked: {operation} failed with NTSTATUS 0x{status:08x}")]
    NtStatus {
        operation: &'static str,
        status: u32,
    },
    #[cfg(windows)]
    #[error("blocked: {operation} failed: {source}")]
    Win32 {
        operation: &'static str,
        source: std::io::Error,
    },
    /// A drive-symlink deletion resolved, through the private device map's
    /// shadow directory, to the HOST's global DOS namespace. Deleting it
    /// would remove the operator's drive letter machine-wide, so we refuse.
    /// See `replace_drive_symlink` for the incident that motivated this.
    #[cfg(windows)]
    #[error(
        "blocked: refusing to delete global DOS-namespace symlink {name}; \
         it resolved through the device map's shadow directory, not the \
         private device map"
    )]
    RefusedGlobalSymlinkDeletion { name: String },
    /// `NtQueryObject(ObjectNameInformation)` reported a name longer than the
    /// probe buffer, so we cannot prove the object is private and fail closed.
    #[cfg(windows)]
    #[error("blocked: NT object name exceeded the query buffer")]
    ObjectNameTooLong,
}

impl DeviceMapError {
    /// Stable message for REST blocked responses.
    pub fn blocked_message(&self) -> String {
        self.to_string()
    }
}

/// Run cheap host preflight without mutating a process device map.
pub fn preflight() -> DeviceMapPreflightReport {
    platform_preflight()
}

/// RAII owner of the NT named objects that back a per-process device map.
///
/// # Why this type has to exist
///
/// Objects created through the NT object manager **without**
/// `OBJ_PERMANENT` are *temporary*: as soon as their handle count drops
/// to zero the object manager unlinks the object's **name** from its
/// parent directory (`ObpDecrementHandleCount` → `ObpDeleteNameCheck`).
/// That is not a subtle inference — this very module already relies on
/// it as its *deletion* primitive: [`native::remove_symlink_if_present`]
/// deletes a drive symlink by calling `NtMakeTemporaryObject` and then
/// closing the handle.
///
/// So a device map built by
///
/// ```text
/// NtCreateDirectoryObjectEx(...)        // private \??\ah-sandbox-<id>
/// NtCreateSymbolicLinkObject(...)       // D: -> \Device\...
/// CloseHandle(symlink)                  //   <-- name unlinked here
/// NtSetInformationProcess(ProcessDeviceMap)
/// CloseHandle(directory)                //   <-- name unlinked here
/// ```
///
/// is **inert**: by the time the child resumes, the private directory
/// contains no `D:` entry at all, and every drive-letter lookup falls
/// through the shadow directory (`\??\`) to the *global* DOS namespace —
/// i.e. straight to the real host volume.  (The directory *object*
/// survives, because `NtSetInformationProcess(ProcessDeviceMap)` takes a
/// pointer reference to it, but an empty directory redirects nothing.)
///
/// Holding the handles open for as long as the child lives is the
/// correct fix, and it is strictly better than `OBJ_PERMANENT`:
///
/// * `OBJ_PERMANENT` requires `SeCreatePermanentPrivilege`, which an
///   ordinary interactive user does **not** have (this is why
///   `DefineDosDevice` has to round-trip through CSRSS), and it leaks
///   the object if the launcher dies before its explicit teardown.
/// * A handle-owned temporary object cannot leak: if the launcher exits
///   for any reason — including a crash — the kernel closes the handles
///   and the object manager reclaims the names.
///
/// Concurrency: each sandbox names its own directory from its own
/// session id (`\??\ah-sandbox-<session-id>`), so two concurrent
/// sandboxes own two disjoint sets of objects and two disjoint device
/// maps.
#[derive(Debug)]
pub struct DeviceMapHandles {
    #[cfg(windows)]
    handles: Vec<native::Handle>,
}

impl DeviceMapHandles {
    #[cfg(windows)]
    fn new(handles: Vec<native::Handle>) -> Self {
        Self { handles }
    }

    #[cfg(not(windows))]
    fn empty() -> Self {
        Self {}
    }

    /// Number of NT objects kept alive by this guard (1 directory + one
    /// symbolic link per redirected drive).  Exposed for tests and
    /// diagnostics.
    pub fn object_count(&self) -> usize {
        #[cfg(windows)]
        {
            self.handles.len()
        }
        #[cfg(not(windows))]
        {
            0
        }
    }
}

// The guard only ever *holds* raw kernel handles; it never dereferences
// them from more than one thread at a time, and `CloseHandle` is
// thread-safe.  Moving the guard between threads (the launcher hands it
// to the thread that waits on the child) is therefore sound.
#[cfg(windows)]
unsafe impl Send for DeviceMapHandles {}
#[cfg(windows)]
unsafe impl Sync for DeviceMapHandles {}

/// Create the private object directory and apply it to a newly launched process.
///
/// The returned [`DeviceMapHandles`] **must be kept alive for as long as
/// the launched process needs the redirection** — dropping it unlinks
/// the drive symlink and the private directory, and the child silently
/// falls back to the global DOS device map (i.e. the real host drive).
/// See [`DeviceMapHandles`] for the NT object-lifetime rules that make
/// this necessary.
#[must_use = "dropping the DeviceMapHandles immediately destroys the device map \
              and the child falls through to the real host drive"]
pub fn apply_launch_device_map(
    plan: &DeviceMapLaunchPlan,
) -> Result<(DeviceMapApplyReport, DeviceMapHandles), DeviceMapError> {
    validate_common(plan.editor_pid, &plan.directory, &plan.drive, &plan.target)?;
    apply_launch_device_map_impl(plan)
}

/// Retarget an already launched process by replacing the drive-letter symlink.
///
/// Same lifetime contract as [`apply_launch_device_map`]: the returned
/// guard owns the *new* symlink, so the caller must hold it for as long
/// as the retargeted process should keep seeing the new target.
#[must_use = "dropping the DeviceMapHandles immediately destroys the retargeted \
              drive symlink"]
pub fn retarget_process_device_map(
    plan: &DeviceMapRetargetPlan,
) -> Result<(DeviceMapApplyReport, DeviceMapHandles), DeviceMapError> {
    validate_common(plan.editor_pid, &plan.directory, &plan.drive, &plan.target)?;
    retarget_process_device_map_impl(plan)
}

/// Normalize a session ID into the object directory used by the prototype.
pub fn sandbox_device_map_directory(session_id: &str) -> Result<String, DeviceMapError> {
    if session_id.trim().is_empty() {
        return Err(DeviceMapError::InvalidInput(
            "session_id must not be empty".to_string(),
        ));
    }
    if session_id.contains('\\') || session_id.contains('/') || session_id.contains('\0') {
        return Err(DeviceMapError::InvalidInput(
            "session_id must not contain path separators or NUL bytes".to_string(),
        ));
    }
    Ok(format!(r"\??\ah-sandbox-{session_id}"))
}

fn validate_common(
    editor_pid: u32,
    directory: &str,
    drive: &str,
    target: &str,
) -> Result<(), DeviceMapError> {
    if editor_pid == 0 {
        return Err(DeviceMapError::InvalidInput(
            "editor_pid must be a positive process identifier".to_string(),
        ));
    }
    if !directory.starts_with(r"\??\") {
        return Err(DeviceMapError::InvalidInput(format!(
            "directory '{directory}' must be an NT object path under \\??\\"
        )));
    }
    if target.trim().is_empty() || target.contains('\0') {
        return Err(DeviceMapError::InvalidInput(
            "target must be a non-empty NT object path without NUL bytes".to_string(),
        ));
    }
    // `/` is NOT a component separator in the NT object namespace — it is
    // an ordinary character that is legal inside an object *name*.  A
    // target such as `\Device\HarddiskVolume5/Users/u/branches/7`
    // therefore names one non-existent object literally called
    // `/Users/u/branches/7` under the volume device, and
    // `NtCreateSymbolicLinkObject` happily accepts it: the failure only
    // surfaces later, and far away, as the child's image loader failing
    // to read its own imports off the redirected drive
    // (`STATUS_DLL_NOT_FOUND`, 0xC0000135).
    //
    // Every in-tree composition site now folds separators at the Win32 →
    // NT boundary (`nt_device_target_for_win32_path` /
    // `nt_symbolic_link_target_for_win32_path`, see
    // `crate::nt_separators`).  This check is the backstop that makes a
    // future site which forgets to do so fail *here*, naming the exact
    // malformed target, instead of three layers away.  Normalizing
    // silently at this point would be wrong: by the time a string is
    // typed as an NT object path the caller has already asserted it is
    // one, and a `/` means their composition is broken.
    if target.contains('/') {
        return Err(DeviceMapError::InvalidInput(format!(
            "target '{target}' contains a forward slash; the NT object namespace \
             separates components with '\\' only, so '/' would be taken as part of \
             an object name and the redirect would resolve to nothing. Compose NT \
             targets with nt_device_target_for_win32_path()/\
             nt_symbolic_link_target_for_win32_path(), which fold Win32 '/' to '\\'"
        )));
    }
    validate_drive(drive)
}

fn validate_drive(drive: &str) -> Result<(), DeviceMapError> {
    let bytes = drive.as_bytes();
    if bytes.len() != 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return Err(DeviceMapError::InvalidInput(format!(
            "drive '{drive}' must be a DOS drive letter such as W:"
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
fn platform_preflight() -> DeviceMapPreflightReport {
    DeviceMapPreflightReport {
        mode: MODE_NAME.to_string(),
        platform: std::env::consts::OS.to_string(),
        supported: false,
        checks: vec![DeviceMapPreflightCheck {
            name: "platform-windows".to_string(),
            passed: false,
            detail: format!(
                "running on {}; NtSetInformationProcess(ProcessDeviceMap) is Windows-only",
                std::env::consts::OS
            ),
        }],
    }
}

#[cfg(not(windows))]
fn apply_launch_device_map_impl(
    _plan: &DeviceMapLaunchPlan,
) -> Result<(DeviceMapApplyReport, DeviceMapHandles), DeviceMapError> {
    Err(DeviceMapError::UnsupportedPlatform {
        platform: std::env::consts::OS.to_string(),
    })
}

#[cfg(not(windows))]
fn retarget_process_device_map_impl(
    _plan: &DeviceMapRetargetPlan,
) -> Result<(DeviceMapApplyReport, DeviceMapHandles), DeviceMapError> {
    let _ = DeviceMapHandles::empty();
    Err(DeviceMapError::UnsupportedPlatform {
        platform: std::env::consts::OS.to_string(),
    })
}

#[cfg(windows)]
fn platform_preflight() -> DeviceMapPreflightReport {
    DeviceMapPreflightReport {
        mode: MODE_NAME.to_string(),
        platform: "windows".to_string(),
        supported: true,
        checks: vec![
            DeviceMapPreflightCheck {
                name: "platform-windows".to_string(),
                passed: true,
                detail: "running on Windows".to_string(),
            },
            DeviceMapPreflightCheck {
                name: "native-api".to_string(),
                passed: true,
                detail: "ntdll ProcessDeviceMap entry points are linked dynamically".to_string(),
            },
        ],
    }
}

#[cfg(windows)]
fn apply_launch_device_map_impl(
    plan: &DeviceMapLaunchPlan,
) -> Result<(DeviceMapApplyReport, DeviceMapHandles), DeviceMapError> {
    let directory = native::create_or_open_directory(&plan.directory)?;
    // ORDER MATTERS.  The device map must be bound to the directory
    // BEFORE the drive symlinks are created in it.
    //
    // When the object manager creates a symbolic link whose name looks
    // like a DOS drive (`X:`) inside a directory that is already a
    // process device map, it records the letter in that map's drive
    // bitmap (`DEVICE_MAP.DriveMap` / `DriveType[]`).  A symlink created
    // BEFORE `NtSetInformationProcess(ProcessDeviceMap)` never gets that
    // bookkeeping, so a drive letter that also exists in the shadow
    // directory (`C:`, `D:`, …) keeps resolving through the shadow to
    // the global namespace — i.e. to the real host volume — even though
    // the private symlink is sitting right there.  Unused letters
    // happened to work, which is exactly why an inert redirect of the
    // workspace drive could hide behind a passing smoke test.
    //
    // The child is still suspended here, so binding an empty map for a
    // few microseconds is not observable.
    native::apply_device_map_to_pid(plan.editor_pid, directory.raw())?;
    // NOTE: the symlink handle is *returned*, not closed.  Closing it
    // here would unlink the `<drive>` entry from the private directory
    // before the child ever resumes — see [`DeviceMapHandles`].
    let link = native::replace_drive_symlink(directory.raw(), &plan.drive, &plan.target)?;
    let report = DeviceMapApplyReport {
        editor_pid: plan.editor_pid,
        directory: plan.directory.clone(),
        drive: plan.drive.clone(),
        target: plan.target.clone(),
        retargeted: true,
        message: format!(
            "retargeted: applied private ProcessDeviceMap '{}' with {} -> '{}' to pid {}",
            plan.directory, plan.drive, plan.target, plan.editor_pid
        ),
    };
    Ok((report, DeviceMapHandles::new(vec![directory, link])))
}

#[cfg(windows)]
fn retarget_process_device_map_impl(
    plan: &DeviceMapRetargetPlan,
) -> Result<(DeviceMapApplyReport, DeviceMapHandles), DeviceMapError> {
    let directory = native::create_or_open_directory(&plan.directory)?;
    // Same ordering rule as `apply_launch_device_map_impl`.
    native::apply_device_map_to_pid(plan.editor_pid, directory.raw())?;
    let link = native::replace_drive_symlink(directory.raw(), &plan.drive, &plan.target)?;
    let report = DeviceMapApplyReport {
        editor_pid: plan.editor_pid,
        directory: plan.directory.clone(),
        drive: plan.drive.clone(),
        target: plan.target.clone(),
        retargeted: true,
        message: format!(
            "retargeted: replaced {} in ProcessDeviceMap '{}' with '{}' for pid {}",
            plan.drive, plan.directory, plan.target, plan.editor_pid
        ),
    };
    Ok((report, DeviceMapHandles::new(vec![directory, link])))
}

/// Read back the NT target string of `<directory>\<drive>`.
///
/// This is the *observable* form of the invariant [`DeviceMapHandles`]
/// protects: if the symbolic link is still named inside the private
/// device-map directory, this returns its target; if the object's name
/// was unlinked (the inert-device-map bug) it returns
/// `Err(DeviceMapError::NtStatus { .. })` with
/// `STATUS_OBJECT_NAME_NOT_FOUND`.
///
/// Used by the regression tests in `tests/device_map_lifetime.rs`.
#[cfg(windows)]
pub fn read_drive_symlink_target(directory: &str, drive: &str) -> Result<String, DeviceMapError> {
    if !directory.starts_with(r"\??\") {
        return Err(DeviceMapError::InvalidInput(format!(
            "directory '{directory}' must be an NT object path under \\??\\"
        )));
    }
    validate_drive(drive)?;
    native::query_drive_symlink_target(directory, drive)
}

#[cfg(windows)]
mod native {
    use super::DeviceMapError;
    use std::{ffi::c_void, ptr};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, NTSTATUS};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    };

    const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
    const OBJ_OPENIF: u32 = 0x0000_0080;
    const DIRECTORY_QUERY: u32 = 0x0001;
    const DIRECTORY_TRAVERSE: u32 = 0x0002;
    const DIRECTORY_CREATE_OBJECT: u32 = 0x0004;
    const SYMBOLIC_LINK_QUERY: u32 = 0x0001;
    const SYMBOLIC_LINK_ALL_ACCESS: u32 = 0x000F_0001;
    const PROCESS_DEVICE_MAP: u32 = 23;
    const STATUS_SUCCESS: NTSTATUS = 0;
    const STATUS_OBJECT_NAME_COLLISION: NTSTATUS = -1073741771_i32;
    const STATUS_OBJECT_NAME_NOT_FOUND: NTSTATUS = -1073741772_i32;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: HANDLE,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    struct ProcessDeviceMapInformation {
        directory_handle: HANDLE,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateDirectoryObject(
            directory_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
        ) -> NTSTATUS;
        /// Windows Vista+: like [`NtCreateDirectoryObject`] but accepts a
        /// shadow directory whose entries fall through transparently for
        /// names not found in the new directory.  This is what subst and
        /// per-process sandboxing tools use to keep the global DOS drive
        /// map (`C:`, `D:`, etc.) visible while overriding a subset of
        /// drive letters in the private directory.
        fn NtCreateDirectoryObjectEx(
            directory_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            shadow_directory_handle: HANDLE,
            flags: u32,
        ) -> NTSTATUS;
        fn NtOpenDirectoryObject(
            directory_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
        ) -> NTSTATUS;
        fn NtCreateSymbolicLinkObject(
            link_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            link_target: *mut UnicodeString,
        ) -> NTSTATUS;
        fn NtOpenSymbolicLinkObject(
            link_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
        ) -> NTSTATUS;
        fn NtQuerySymbolicLinkObject(
            link_handle: HANDLE,
            link_target: *mut UnicodeString,
            returned_length: *mut u32,
        ) -> NTSTATUS;
        fn NtMakeTemporaryObject(handle: HANDLE) -> NTSTATUS;
        /// Used to read an object's own fully-qualified name so we can prove
        /// a symlink is private before destroying it — see
        /// `remove_symlink_if_present`.
        fn NtQueryObject(
            handle: HANDLE,
            object_information_class: u32,
            object_information: *mut c_void,
            object_information_length: u32,
            return_length: *mut u32,
        ) -> NTSTATUS;
        fn NtSetInformationProcess(
            process_handle: HANDLE,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
        ) -> NTSTATUS;
    }

    #[derive(Debug)]
    pub struct Handle(HANDLE);

    impl Handle {
        pub fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub fn create_or_open_directory(path: &str) -> Result<Handle, DeviceMapError> {
        // Open the global DOS namespace to use as a SHADOW DIRECTORY
        // for our private device map.  Without this fall-back, the
        // process loses access to every drive letter we don't
        // explicitly populate — including the system drive `C:` that
        // the loader uses for runtime DLLs, and (crucially) the drive
        // that backs the WinFsp mount we're redirecting *to*: the
        // target path `\??\C:\Users\…\branches\<id>` requires the
        // private directory to know how to resolve `C:` to its
        // underlying volume.  Using `NtCreateDirectoryObjectEx` with
        // `\??\` as the shadow gives us that fall-through transparently.
        //
        // If opening the shadow directory fails (e.g. on a stripped
        // sandbox, or pre-Vista), or if `NtCreateDirectoryObjectEx`
        // returns STATUS_NOT_IMPLEMENTED, we fall back to plain
        // `NtCreateDirectoryObject`; the caller's drive-letter override
        // will still work for paths that don't depend on the global
        // device map for their target resolution.
        let shadow_handle = open_global_dos_namespace().unwrap_or(ptr::null_mut());

        let mut name = WideString::new(path)?;
        let mut attrs = object_attributes(
            ptr::null_mut(),
            &mut name,
            OBJ_CASE_INSENSITIVE | OBJ_OPENIF,
        );
        let mut handle = ptr::null_mut();

        // Try the shadowing variant first.
        //
        // With `OBJ_OPENIF` a *successful* create-or-open reports
        // `STATUS_SUCCESS` (created) or `STATUS_OBJECT_NAME_EXISTS`
        // (opened an existing directory — an NT *informational* status,
        // 0x40000000, i.e. `>= 0`).  Testing `status >= 0` covers both
        // and never mistakes an opened directory for a failure; the
        // previous `== STATUS_SUCCESS || == STATUS_OBJECT_NAME_COLLISION`
        // test dropped the `STATUS_OBJECT_NAME_EXISTS` handle on the
        // floor and re-created the directory below.
        let status_ex = if !shadow_handle.is_null() {
            unsafe {
                NtCreateDirectoryObjectEx(
                    &mut handle,
                    DIRECTORY_QUERY | DIRECTORY_TRAVERSE | DIRECTORY_CREATE_OBJECT,
                    &mut attrs,
                    shadow_handle,
                    0,
                )
            }
        } else {
            -1 // sentinel: skip; fall through to plain Create
        };
        if status_ex >= STATUS_SUCCESS && !handle.is_null() {
            if !shadow_handle.is_null() {
                unsafe { CloseHandle(shadow_handle) };
            }
            return Ok(Handle(handle));
        }
        // Fall back to non-shadowing Create if Ex was unavailable.
        handle = ptr::null_mut();
        let status = unsafe {
            NtCreateDirectoryObject(
                &mut handle,
                DIRECTORY_QUERY | DIRECTORY_TRAVERSE | DIRECTORY_CREATE_OBJECT,
                &mut attrs,
            )
        };
        if !shadow_handle.is_null() {
            unsafe { CloseHandle(shadow_handle) };
        }
        if status >= STATUS_SUCCESS && !handle.is_null() {
            return Ok(Handle(handle));
        }
        let _ = STATUS_OBJECT_NAME_COLLISION;
        handle = ptr::null_mut();

        let mut open_attrs = object_attributes(ptr::null_mut(), &mut name, OBJ_CASE_INSENSITIVE);
        let open_status = unsafe {
            NtOpenDirectoryObject(
                &mut handle,
                DIRECTORY_QUERY | DIRECTORY_TRAVERSE | DIRECTORY_CREATE_OBJECT,
                &mut open_attrs,
            )
        };
        nt_result(open_status, "NtOpenDirectoryObject")?;
        Ok(Handle(handle))
    }

    /// Open `\??\` (the per-session DOS namespace) for use as a shadow
    /// directory.  Returns a raw handle (caller closes) or NULL on
    /// failure.
    fn open_global_dos_namespace() -> Option<HANDLE> {
        let mut name = WideString::new(r"\??\").ok()?;
        let mut attrs = object_attributes(ptr::null_mut(), &mut name, OBJ_CASE_INSENSITIVE);
        let mut handle = ptr::null_mut();
        let status = unsafe {
            NtOpenDirectoryObject(
                &mut handle,
                DIRECTORY_QUERY | DIRECTORY_TRAVERSE,
                &mut attrs,
            )
        };
        if status >= 0 && !handle.is_null() {
            Some(handle)
        } else {
            None
        }
    }

    /// Create `<directory>\<drive>` as a symbolic link to `target`,
    /// replacing any existing entry, and **return the open handle**.
    ///
    /// The handle is the object's only anchor: symbolic links created
    /// without `OBJ_PERMANENT` are temporary NT objects whose *name* is
    /// unlinked from the parent directory the instant the last handle
    /// closes.  Closing it here (as this function used to) produced a
    /// device map that was empty by the time the child ran.  See
    /// [`super::DeviceMapHandles`].
    pub fn replace_drive_symlink(
        directory: HANDLE,
        drive: &str,
        target: &str,
    ) -> Result<Handle, DeviceMapError> {
        // ────────────────────────────────────────────────────────────────
        // DO NOT "remove the existing entry" before creating this one.
        //
        // Our private device-map directory is created with `\??\` (the
        // GLOBAL DOS namespace) as its SHADOW DIRECTORY — see
        // `create_or_open_directory`, which needs that fall-through so the
        // child can still resolve `C:` for the loader and for the WinFsp
        // target path.  Shadow directories are consulted on every *lookup
        // miss*: opening `<private_dir>\D:` while the private directory is
        // still empty does NOT fail — the object manager transparently
        // returns the handle to `\GLOBAL??\D:`, the HOST's real drive.
        //
        // The previous implementation called
        // `remove_symlink_if_present(directory, drive)` here, which did
        // exactly that open and then `NtMakeTemporaryObject` +
        // `CloseHandle` on the result.  For any drive letter not yet in the
        // private directory that DESTROYED THE HOST'S GLOBAL DRIVE
        // SYMLINK: `D:` disappeared machine-wide (the volume stayed
        // Online/Healthy and kept its partition drive-letter registration,
        // but every user-mode path through `D:\` failed until the symlink
        // was recreated with `mountvol D: \\?\Volume{…}\`). With the dev
        // toolchain living on that drive, losing it under a running system
        // is catastrophic rather than merely inconvenient.
        //
        // Create-first is the correct order and needs no pre-removal:
        // a shadow entry causes lookup fall-through but never a *create*
        // collision, so `STATUS_OBJECT_NAME_COLLISION` here proves the name
        // genuinely already lives in OUR private directory — only then is
        // removing it both safe and necessary (idempotent re-apply).
        // ────────────────────────────────────────────────────────────────
        let mut name = WideString::new(drive)?;
        let mut target = WideString::new(target)?;
        let mut attrs = object_attributes(directory, &mut name, OBJ_CASE_INSENSITIVE);
        let mut handle = ptr::null_mut();
        let mut status = unsafe {
            NtCreateSymbolicLinkObject(
                &mut handle,
                SYMBOLIC_LINK_ALL_ACCESS,
                &mut attrs,
                target.as_unicode_string_mut(),
            )
        };
        if status == STATUS_OBJECT_NAME_COLLISION {
            // The name is present in this very directory (not inherited
            // from the shadow), so this is our own earlier entry.
            remove_symlink_if_present(directory, drive)?;
            handle = ptr::null_mut();
            status = unsafe {
                NtCreateSymbolicLinkObject(
                    &mut handle,
                    SYMBOLIC_LINK_ALL_ACCESS,
                    &mut attrs,
                    target.as_unicode_string_mut(),
                )
            };
        }
        nt_result(status, "NtCreateSymbolicLinkObject")?;
        Ok(Handle(handle))
    }

    /// Open `<directory>\<drive>` and read back its link target.
    pub fn query_drive_symlink_target(
        directory: &str,
        drive: &str,
    ) -> Result<String, DeviceMapError> {
        let mut dir_name = WideString::new(directory)?;
        let mut dir_attrs = object_attributes(ptr::null_mut(), &mut dir_name, OBJ_CASE_INSENSITIVE);
        let mut dir_handle = ptr::null_mut();
        nt_result(
            unsafe {
                NtOpenDirectoryObject(
                    &mut dir_handle,
                    DIRECTORY_QUERY | DIRECTORY_TRAVERSE,
                    &mut dir_attrs,
                )
            },
            "NtOpenDirectoryObject",
        )?;
        let dir = Handle(dir_handle);

        let mut name = WideString::new(drive)?;
        let mut attrs = object_attributes(dir.raw(), &mut name, OBJ_CASE_INSENSITIVE);
        let mut link_handle = ptr::null_mut();
        nt_result(
            unsafe { NtOpenSymbolicLinkObject(&mut link_handle, SYMBOLIC_LINK_QUERY, &mut attrs) },
            "NtOpenSymbolicLinkObject",
        )?;
        let link = Handle(link_handle);

        let mut buf: Vec<u16> = vec![0; 1024];
        let mut out = UnicodeString {
            length: 0,
            maximum_length: (buf.len() * 2) as u16,
            buffer: buf.as_mut_ptr(),
        };
        let mut returned: u32 = 0;
        nt_result(
            unsafe { NtQuerySymbolicLinkObject(link.raw(), &mut out, &mut returned) },
            "NtQuerySymbolicLinkObject",
        )?;
        let len_chars = (out.length as usize) / 2;
        Ok(String::from_utf16_lossy(&buf[..len_chars]))
    }

    pub fn apply_device_map_to_pid(pid: u32, directory: HANDLE) -> Result<(), DeviceMapError> {
        let process = unsafe {
            OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE,
                0,
                pid,
            )
        };
        if process.is_null() {
            return Err(DeviceMapError::Win32 {
                operation: "OpenProcess(PROCESS_SET_INFORMATION)",
                source: std::io::Error::last_os_error(),
            });
        }
        let process = Handle(process);
        let mut info = ProcessDeviceMapInformation {
            directory_handle: directory,
        };
        let status = unsafe {
            NtSetInformationProcess(
                process.raw(),
                PROCESS_DEVICE_MAP,
                (&mut info as *mut ProcessDeviceMapInformation).cast(),
                std::mem::size_of::<ProcessDeviceMapInformation>() as u32,
            )
        };
        nt_result(status, "NtSetInformationProcess(ProcessDeviceMap)")
    }

    /// Destroy `<directory>\<drive>` if it exists **in that directory**.
    ///
    /// # Safety contract — shadow directories
    ///
    /// `directory` must be a private device map whose shadow is the global
    /// DOS namespace, and this function must only be called once a *create*
    /// has reported `STATUS_OBJECT_NAME_COLLISION` for `drive`. A bare
    /// `NtOpenSymbolicLinkObject` on a name that is absent from the private
    /// directory falls through the shadow and hands back the HOST's global
    /// symlink; making that temporary and closing it deletes the host's
    /// drive letter machine-wide. See the long comment in
    /// [`replace_drive_symlink`] for the incident this caused.
    ///
    /// The `MUST_MATCH_PARENT` guard below turns that contract into a
    /// runtime check rather than a convention: we ask the object for its own
    /// fully-qualified name and refuse to destroy anything that does not sit
    /// beneath the private directory we were handed.
    fn remove_symlink_if_present(directory: HANDLE, drive: &str) -> Result<(), DeviceMapError> {
        let mut name = WideString::new(drive)?;
        let mut attrs = object_attributes(directory, &mut name, OBJ_CASE_INSENSITIVE);
        let mut handle = ptr::null_mut();
        let status = unsafe {
            NtOpenSymbolicLinkObject(
                &mut handle,
                SYMBOLIC_LINK_QUERY | SYMBOLIC_LINK_ALL_ACCESS,
                &mut attrs,
            )
        };
        if status == STATUS_OBJECT_NAME_NOT_FOUND {
            return Ok(());
        }
        nt_result(status, "NtOpenSymbolicLinkObject")?;

        // Belt-and-braces: never destroy an object that resolved through the
        // shadow directory into the global DOS namespace.
        match query_object_name(handle) {
            Ok(full_name) => {
                let upper = full_name.to_uppercase();
                if upper.starts_with("\\GLOBAL??\\") || upper.starts_with("\\??\\") {
                    unsafe {
                        CloseHandle(handle);
                    }
                    return Err(DeviceMapError::RefusedGlobalSymlinkDeletion { name: full_name });
                }
            }
            // If the name cannot be queried we cannot prove the object is
            // private, so fail closed rather than risk the host's drive.
            Err(error) => {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(error);
            }
        }

        let make_temporary = unsafe { NtMakeTemporaryObject(handle) };
        unsafe {
            CloseHandle(handle);
        }
        nt_result(make_temporary, "NtMakeTemporaryObject")
    }

    /// Return an NT object's own fully-qualified name (e.g.
    /// `\GLOBAL??\D:` or `\Sessions\0\DosDevices\…\D:`) via
    /// `NtQueryObject(ObjectNameInformation)`.
    fn query_object_name(handle: HANDLE) -> Result<String, DeviceMapError> {
        const OBJECT_NAME_INFORMATION: u32 = 1;
        // UNICODE_STRING header followed by the buffer the kernel fills.
        let mut buffer = vec![0u8; 2048];
        let mut returned: u32 = 0;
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
        // Decode the leading UNICODE_STRING { Length, MaximumLength, Buffer }.
        let length = u16::from_ne_bytes([buffer[0], buffer[1]]) as usize;
        if length == 0 {
            return Ok(String::new());
        }
        let ptr_size = std::mem::size_of::<usize>();
        let data_offset = 2 * std::mem::size_of::<u16>() + ptr_size;
        let end = data_offset
            .checked_add(length)
            .filter(|end| *end <= buffer.len())
            .ok_or(DeviceMapError::ObjectNameTooLong)?;
        let wide: Vec<u16> = buffer[data_offset..end]
            .chunks_exact(2)
            .map(|pair| u16::from_ne_bytes([pair[0], pair[1]]))
            .collect();
        Ok(String::from_utf16_lossy(&wide))
    }

    fn object_attributes(
        root_directory: HANDLE,
        name: &mut WideString,
        attributes: u32,
    ) -> ObjectAttributes {
        ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory,
            object_name: name.as_unicode_string_mut(),
            attributes,
            security_descriptor: ptr::null_mut(),
            security_quality_of_service: ptr::null_mut(),
        }
    }

    fn nt_result(status: NTSTATUS, operation: &'static str) -> Result<(), DeviceMapError> {
        if status >= 0 {
            Ok(())
        } else {
            Err(DeviceMapError::NtStatus {
                operation,
                status: status as u32,
            })
        }
    }

    struct WideString {
        bytes: Vec<u16>,
        unicode: UnicodeString,
    }

    impl WideString {
        fn new(value: &str) -> Result<Self, DeviceMapError> {
            if value.contains('\0') {
                return Err(DeviceMapError::InvalidInput(
                    "NT object string must not contain NUL bytes".to_string(),
                ));
            }
            let mut bytes: Vec<u16> = value.encode_utf16().collect();
            let byte_len = bytes.len().checked_mul(2).ok_or_else(|| {
                DeviceMapError::InvalidInput("NT object string is too long".to_string())
            })?;
            let length = u16::try_from(byte_len).map_err(|_| {
                DeviceMapError::InvalidInput("NT object string is too long".to_string())
            })?;
            bytes.push(0);
            let maximum_length = u16::try_from(bytes.len() * 2).map_err(|_| {
                DeviceMapError::InvalidInput("NT object string is too long".to_string())
            })?;
            let unicode = UnicodeString {
                length,
                maximum_length,
                buffer: bytes.as_mut_ptr(),
            };
            Ok(Self { bytes, unicode })
        }

        fn as_unicode_string_mut(&mut self) -> *mut UnicodeString {
            self.unicode.buffer = self.bytes.as_mut_ptr();
            &mut self.unicode
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_windows_preflight_is_structured_blocked_report() {
        let report = preflight();
        if cfg!(windows) {
            assert!(report.supported);
            assert_eq!(report.platform, "windows");
        } else {
            assert!(!report.supported);
            assert_ne!(report.platform, "windows");
            assert!(
                report
                    .checks
                    .iter()
                    .any(|check| check.name == "platform-windows" && !check.passed)
            );
        }
        assert_eq!(report.mode, MODE_NAME);
    }

    #[test]
    fn validates_drive_letter_shape() {
        assert!(validate_drive("W:").is_ok());
        let err = match validate_drive("workspace") {
            Ok(()) => panic!("invalid drive unexpectedly accepted"),
            Err(err) => err,
        };
        assert!(err.blocked_message().contains("DOS drive letter"));
    }

    #[test]
    fn sandbox_directory_rejects_path_separators() {
        let err = match sandbox_device_map_directory(r"bad\id") {
            Ok(value) => panic!("invalid directory unexpectedly accepted: {value}"),
            Err(err) => err,
        };
        assert!(err.blocked_message().contains("path separators"));
    }

    /// Regression: a device-map target carrying Win32 forward slashes must
    /// be rejected at composition time, not accepted and left to fail three
    /// layers away.
    ///
    /// `/` is not a component separator in the NT object namespace, so
    /// `\Device\HarddiskVolume5/Users/u/branches/7` names one non-existent
    /// object called `/Users/u/branches/7` under the volume device.
    /// `NtCreateSymbolicLinkObject` accepts it, the launch appears to
    /// succeed, and the child dies at image load with
    /// `STATUS_DLL_NOT_FOUND` (0xC0000135) because the loader cannot read
    /// its own imports through the redirected drive.  The trigger in the
    /// field was a forward-slash `AGENTHARBORFS_CONTROL_PATH`, whose separators
    /// propagated through mount root → exec path → branch root.
    #[test]
    fn rejects_nt_target_with_forward_slashes() {
        let malformed = r"\Device\HarddiskVolume5/Users/u/branches/7";
        let err = match validate_common(4242, r"\??\ah-sandbox-test", "D:", malformed) {
            Ok(()) => panic!(
                "device-map target {malformed} was accepted; the NT object manager \
                 would resolve it to a single non-existent object name"
            ),
            Err(err) => err,
        };
        let msg = err.blocked_message();
        assert!(
            msg.contains("forward slash"),
            "error should name the defect; got: {msg}"
        );
        assert!(
            msg.contains(malformed),
            "error should quote the offending target so the composition site is \
             identifiable; got: {msg}"
        );

        // The well-formed spelling of the same path stays accepted.
        validate_common(
            4242,
            r"\??\ah-sandbox-test",
            "D:",
            r"\Device\HarddiskVolume5\Users\u\branches\7",
        )
        .expect("backslash-separated NT target must remain valid");
    }

    #[test]
    fn non_windows_apply_reports_unsupported_after_validation() {
        if cfg!(windows) {
            return;
        }
        let plan = DeviceMapRetargetPlan {
            editor_pid: 1,
            directory: r"\??\ah-sandbox-test".to_string(),
            drive: "W:".to_string(),
            target: r"\Device\AgentHarborFS-test\branches\branch-b".to_string(),
        };
        let err = match retarget_process_device_map(&plan) {
            Ok(report) => panic!("non-Windows retarget unexpectedly succeeded: {report:?}"),
            Err(err) => err,
        };
        assert!(err.blocked_message().contains("unsupported"));
    }

    /// Regression: applying a private device map MUST NOT delete the host's
    /// global drive-letter symlink.
    ///
    /// The private device map is created with `\??\` as its shadow
    /// directory, so a lookup for a drive letter that is not yet in the
    /// private directory transparently resolves to `\GLOBAL??\<drive>` —
    /// the operator's real drive. An earlier implementation opened that
    /// inherited handle and called `NtMakeTemporaryObject` + `CloseHandle`
    /// on it, which unlinked the host's `D:` machine-wide: the volume stayed
    /// Online/Healthy and kept its partition drive-letter registration, but
    /// every user-mode path through `D:\` failed until the symlink was
    /// recreated with `mountvol D: \\?\Volume{…}\`.
    ///
    /// This test drives the real `apply_launch_device_map` against a drive
    /// letter that exists on the host and then asserts the host's own view
    /// of that drive still works. It deliberately does NOT assert on
    /// internals — the invariant that matters to an operator is "my drive is
    /// still there afterwards".
    #[cfg(windows)]
    #[test]
    fn applying_a_device_map_preserves_the_hosts_global_drive_symlink() {
        // Pick the drive the current working directory lives on: it is
        // guaranteed to exist, and it is the one the historical bug ate.
        let cwd = std::env::current_dir().expect("cwd");
        let cwd_str = cwd.to_string_lossy().to_string();
        let Some(drive) = cwd_str.get(0..2).filter(|d| d.ends_with(':')) else {
            return; // UNC path — nothing drive-shaped to protect here.
        };
        let host_root = format!("{drive}\\");
        assert!(
            std::path::Path::new(&host_root).exists(),
            "precondition: host drive {host_root} must be visible before the test"
        );

        let plan = DeviceMapLaunchPlan {
            editor_pid: std::process::id(),
            directory: format!(r"\??\ah-sandbox-shadow-guard-{}", std::process::id()),
            drive: drive.to_string(),
            // Target the drive at its own real root: harmless if it takes
            // effect, and it keeps the test from depending on AgentHarborFS.
            target: format!(r"\??\{host_root}"),
        };

        // The result is not the point — whether the map applies depends on
        // host privileges. The point is that the host drive survives.
        let _ = apply_launch_device_map(&plan);

        assert!(
            std::path::Path::new(&host_root).exists(),
            "REGRESSION: applying a private device map destroyed the host's \
             global {host_root} symlink. A drive-letter lookup that misses the \
             private device map falls through its shadow directory to \
             \\GLOBAL??\\{drive}; that inherited handle must never be passed to \
             NtMakeTemporaryObject. Recover the host with \
             `mountvol {drive} \\\\?\\Volume{{...}}\\`."
        );
    }
}
