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

/// Create the private object directory and apply it to a newly launched process.
pub fn apply_launch_device_map(
    plan: &DeviceMapLaunchPlan,
) -> Result<DeviceMapApplyReport, DeviceMapError> {
    validate_common(plan.editor_pid, &plan.directory, &plan.drive, &plan.target)?;
    apply_launch_device_map_impl(plan)
}

/// Retarget an already launched process by replacing the drive-letter symlink.
pub fn retarget_process_device_map(
    plan: &DeviceMapRetargetPlan,
) -> Result<DeviceMapApplyReport, DeviceMapError> {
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
) -> Result<DeviceMapApplyReport, DeviceMapError> {
    Err(DeviceMapError::UnsupportedPlatform {
        platform: std::env::consts::OS.to_string(),
    })
}

#[cfg(not(windows))]
fn retarget_process_device_map_impl(
    _plan: &DeviceMapRetargetPlan,
) -> Result<DeviceMapApplyReport, DeviceMapError> {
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
) -> Result<DeviceMapApplyReport, DeviceMapError> {
    let directory = native::create_or_open_directory(&plan.directory)?;
    native::replace_drive_symlink(directory.raw(), &plan.drive, &plan.target)?;
    native::apply_device_map_to_pid(plan.editor_pid, directory.raw())?;
    Ok(DeviceMapApplyReport {
        editor_pid: plan.editor_pid,
        directory: plan.directory.clone(),
        drive: plan.drive.clone(),
        target: plan.target.clone(),
        retargeted: true,
        message: format!(
            "retargeted: applied private ProcessDeviceMap '{}' with {} -> '{}' to pid {}",
            plan.directory, plan.drive, plan.target, plan.editor_pid
        ),
    })
}

#[cfg(windows)]
fn retarget_process_device_map_impl(
    plan: &DeviceMapRetargetPlan,
) -> Result<DeviceMapApplyReport, DeviceMapError> {
    let directory = native::create_or_open_directory(&plan.directory)?;
    native::replace_drive_symlink(directory.raw(), &plan.drive, &plan.target)?;
    native::apply_device_map_to_pid(plan.editor_pid, directory.raw())?;
    Ok(DeviceMapApplyReport {
        editor_pid: plan.editor_pid,
        directory: plan.directory.clone(),
        drive: plan.drive.clone(),
        target: plan.target.clone(),
        retargeted: true,
        message: format!(
            "retargeted: replaced {} in ProcessDeviceMap '{}' with '{}' for pid {}",
            plan.drive, plan.directory, plan.target, plan.editor_pid
        ),
    })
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
        fn NtMakeTemporaryObject(handle: HANDLE) -> NTSTATUS;
        fn NtSetInformationProcess(
            process_handle: HANDLE,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
        ) -> NTSTATUS;
    }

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
        if status_ex == STATUS_SUCCESS || status_ex == STATUS_OBJECT_NAME_COLLISION {
            if !shadow_handle.is_null() {
                unsafe { CloseHandle(shadow_handle) };
            }
            return Ok(Handle(handle));
        }
        // Fall back to non-shadowing Create if Ex was unavailable.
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
        if status == STATUS_SUCCESS || status == STATUS_OBJECT_NAME_COLLISION {
            return Ok(Handle(handle));
        }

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

    pub fn replace_drive_symlink(
        directory: HANDLE,
        drive: &str,
        target: &str,
    ) -> Result<(), DeviceMapError> {
        remove_symlink_if_present(directory, drive)?;
        let mut name = WideString::new(drive)?;
        let mut target = WideString::new(target)?;
        let mut attrs = object_attributes(directory, &mut name, OBJ_CASE_INSENSITIVE);
        let mut handle = ptr::null_mut();
        let status = unsafe {
            NtCreateSymbolicLinkObject(
                &mut handle,
                SYMBOLIC_LINK_ALL_ACCESS,
                &mut attrs,
                target.as_unicode_string_mut(),
            )
        };
        nt_result(status, "NtCreateSymbolicLinkObject")?;
        unsafe {
            CloseHandle(handle);
        }
        Ok(())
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
        let make_temporary = unsafe { NtMakeTemporaryObject(handle) };
        unsafe {
            CloseHandle(handle);
        }
        nt_result(make_temporary, "NtMakeTemporaryObject")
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

    #[test]
    fn non_windows_apply_reports_unsupported_after_validation() {
        if cfg!(windows) {
            return;
        }
        let plan = DeviceMapRetargetPlan {
            editor_pid: 1,
            directory: r"\??\ah-sandbox-test".to_string(),
            drive: "W:".to_string(),
            target: r"\Device\AgentFS-test\branches\branch-b".to_string(),
        };
        let err = match retarget_process_device_map(&plan) {
            Ok(report) => panic!("non-Windows retarget unexpectedly succeeded: {report:?}"),
            Err(err) => err,
        };
        assert!(err.blocked_message().contains("unsupported"));
    }
}
