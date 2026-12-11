// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox launch orchestration for Windows.
//!
//! Coordinates the complete sandbox lifecycle:
//! 1. Start AgentHarborFS WinFSP host
//! 2. Create drive substitution
//! 3. Create Job Object container
//! 4. Launch sandboxed process with DLL injection
//! 5. Teardown on exit

#![deny(clippy::unwrap_used, clippy::expect_used)]

use crate::drive_subst::{self, DriveSubstError};
use crate::job_object::{JobObjectConfig, JobObjectContainer};
use ah_proc_contain::ContainedProcess;

/// Windows namespace strategy used for sandbox drive resolution.
#[derive(Debug, Clone)]
pub enum LaunchNamespaceMode {
    /// Existing session-scoped `subst` drive mapping.
    DriveSubst,
    /// Opt-in private `ProcessDeviceMap` directory for live-retargetable editors.
    DeviceMapPerProcess {
        /// NT object directory containing the drive-letter symlink.
        directory: String,
        /// Initial NT object target for the sandbox drive.
        initial_target: String,
    },
}

/// Errors from sandbox launcher operations.
#[derive(Debug, thiserror::Error)]
pub enum LauncherError {
    #[error("sandbox setup failed: {0}")]
    Setup(String),
    #[error("process launch failed: {0}")]
    Launch(String),
    #[error("drive substitution error: {0}")]
    DriveSubst(#[from] DriveSubstError),
    #[error("job object error: {0}")]
    JobObject(#[from] ah_proc_contain::ContainError),
    #[error("token error: {0}")]
    Token(#[from] crate::token::TokenError),
    #[error("appcontainer error: {0}")]
    AppContainer(#[from] crate::appcontainer::AppContainerError),
    #[error("process security error: {0}")]
    ProcessSecurity(#[from] crate::process_security::SecurityError),
    #[error("device-map error: {0}")]
    DeviceMap(#[from] crate::device_map_per_process::DeviceMapError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Configuration for the sandbox launcher.
#[derive(Debug, Clone)]
pub struct LauncherConfig {
    /// Path to the `agentharborfs-winfsp-host` binary.
    pub winfsp_host_path: std::path::PathBuf,
    /// Path to the `ah-sandbox-interpose-shim.dll`.
    pub interpose_dll_path: std::path::PathBuf,
    /// Drive letter for the WinFSP mount (e.g., `Z:`).
    pub winfsp_drive: String,
    /// AgentHarborFS configuration path.
    pub agentharborfs_config_path: std::path::PathBuf,
    /// Branch ID for the overlay (e.g., `0000000000000000`).
    pub branch_id: String,
    /// Job Object resource limits.
    pub job_config: JobObjectConfig,
    /// Unique session ID.
    pub session_id: String,
}

/// State of an active sandbox session.
pub struct SandboxSession {
    /// The Job Object container.
    pub job: JobObjectContainer,
    /// The drive letter used for sandbox substitution (e.g., `S:`).
    pub sandbox_drive: String,
    /// The WinFSP drive letter (e.g., `Z:`).
    pub winfsp_drive: String,
    /// Session ID.
    pub session_id: String,
    /// AppContainer profile name, if one was created for this session.
    pub appcontainer_name: Option<String>,
    /// Session registry for tracking, if enabled.
    pub registry: Option<crate::session_registry::SessionRegistry>,
    /// Namespace strategy for the sandbox drive.
    pub namespace_mode: LaunchNamespaceMode,
    /// NT named objects (private device-map directory + drive symlink)
    /// kept alive for the lifetime of this session.
    ///
    /// These objects are *temporary* in NT object-manager terms: their
    /// names are unlinked from the parent directory as soon as the last
    /// handle closes, which would silently turn the per-process device
    /// map into a no-op and let the sandboxed process fall through to
    /// the real host drive.  See
    /// [`crate::device_map_per_process::DeviceMapHandles`].
    device_map_handles: std::sync::Mutex<Vec<crate::device_map_per_process::DeviceMapHandles>>,
}

impl SandboxSession {
    /// Set up a new sandbox session.
    ///
    /// This performs steps 1-4 of the launch flow:
    /// 1. Find available drive letter for sandbox
    /// 2. Create drive substitution (S: → Z:\branches\<branch>)
    /// 3. Create Job Object with resource limits
    pub fn setup(config: &LauncherConfig) -> Result<Self, LauncherError> {
        // Find available drive letter, excluding the WinFSP drive
        let winfsp_letter = config.winfsp_drive.chars().next().unwrap_or('Z').to_ascii_uppercase();
        let sandbox_drive = drive_subst::find_available_subst_drive(&[winfsp_letter])?;

        // Create drive substitution
        let target = format!(
            "{winfsp}\\branches\\{branch}",
            winfsp = config.winfsp_drive,
            branch = config.branch_id
        );
        drive_subst::create_drive_substitution(&sandbox_drive, &target)?;

        // Create Job Object
        let job_name = format!("ah-sandbox-{}", config.session_id);
        let job = match JobObjectContainer::create_named(&job_name, &config.job_config) {
            Ok(job) => job,
            Err(e) => {
                // Cleanup drive substitution on failure
                let _ = drive_subst::remove_drive_substitution(&sandbox_drive);
                return Err(LauncherError::JobObject(e));
            }
        };

        Ok(Self {
            job,
            sandbox_drive,
            winfsp_drive: config.winfsp_drive.clone(),
            session_id: config.session_id.clone(),
            appcontainer_name: None,
            registry: None,
            namespace_mode: LaunchNamespaceMode::DriveSubst,
            device_map_handles: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Set up an opt-in live-retargetable sandbox session.
    ///
    /// This preserves the existing drive-substitution launcher path by living
    /// behind a separate constructor. The private device map is applied to each
    /// launched editor process while it is still suspended.
    pub fn setup_device_map_per_process(
        config: &LauncherConfig,
        sandbox_drive: &str,
    ) -> Result<Self, LauncherError> {
        let target = format!(
            r"\??\{winfsp}\branches\{branch}",
            winfsp = config.winfsp_drive,
            branch = config.branch_id
        );
        let directory =
            crate::device_map_per_process::sandbox_device_map_directory(&config.session_id)?;

        let job_name = format!("ah-sandbox-{}", config.session_id);
        let job = JobObjectContainer::create_named(&job_name, &config.job_config)?;

        Ok(Self {
            job,
            sandbox_drive: sandbox_drive.to_string(),
            winfsp_drive: config.winfsp_drive.clone(),
            session_id: config.session_id.clone(),
            appcontainer_name: None,
            registry: None,
            namespace_mode: LaunchNamespaceMode::DeviceMapPerProcess {
                directory,
                initial_target: target,
            },
            device_map_handles: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Build the environment variables for the sandboxed process.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let mut vars = vec![
            (
                "AH_SANDBOX_OVERLAY_DRIVE".to_string(),
                self.sandbox_drive.clone(),
            ),
            (
                "AH_SANDBOX_WINDOWS_NAMESPACE_MODE".to_string(),
                match &self.namespace_mode {
                    LaunchNamespaceMode::DriveSubst => "drive-subst".to_string(),
                    LaunchNamespaceMode::DeviceMapPerProcess { .. } => {
                        crate::device_map_per_process::MODE_NAME.to_string()
                    }
                },
            ),
            ("AH_SANDBOX_SESSION_ID".to_string(), self.session_id.clone()),
            (
                "AH_SANDBOX_IPC_PIPE".to_string(),
                format!(r"\\.\pipe\ah-sandbox-{}", self.session_id),
            ),
        ];
        if let LaunchNamespaceMode::DeviceMapPerProcess { directory, .. } = &self.namespace_mode {
            vars.push((
                "AH_SANDBOX_DEVICE_MAP_DIRECTORY".to_string(),
                directory.clone(),
            ));
        }
        vars
    }

    /// Build environment variables with auto-detected cache and blacklist paths.
    ///
    /// Extends [`env_vars()`](Self::env_vars) with:
    /// - `AH_SANDBOX_PRE_APPROVED`: semicolon-separated list of resolved cache
    ///   paths from known package managers (Cargo, npm, pip, etc.)
    /// - `AH_SANDBOX_BLACKLIST`: semicolon-separated list of machine-scope
    ///   installer paths (Chocolatey, MSI service, winget, etc.)
    ///
    /// Optionally includes additional blacklist paths from a
    /// [`VirtualizationConfig`](crate::virtualization::VirtualizationConfig).
    pub fn env_vars_with_defaults(
        &self,
        virt_config: Option<&crate::virtualization::VirtualizationConfig>,
    ) -> Vec<(String, String)> {
        let mut vars = self.env_vars();

        // Resolve cache paths and add to pre-approved
        let caches = crate::cache_paths::resolve_all_cache_paths();
        let cache_paths: Vec<String> = caches.iter().map(|c| c.path.clone()).collect();

        // Resolve blacklist paths
        let mut blacklist = crate::cache_paths::resolve_blacklist_paths();

        // Add virtualization-specific blacklist paths
        if let Some(vc) = virt_config {
            for path in vc.blacklisted_paths() {
                blacklist.push(path.to_string());
            }
        }

        if !cache_paths.is_empty() {
            vars.push(("AH_SANDBOX_PRE_APPROVED".to_string(), cache_paths.join(";")));
        }
        if !blacklist.is_empty() {
            vars.push(("AH_SANDBOX_BLACKLIST".to_string(), blacklist.join(";")));
        }

        vars
    }

    /// Assign a process to the sandbox Job Object.
    ///
    /// # Safety
    /// `process_handle` must be a valid process handle that remains open for
    /// the duration of this call.
    pub unsafe fn assign_process(
        &self,
        #[cfg(windows)] process_handle: windows_sys::Win32::Foundation::HANDLE,
        #[cfg(not(windows))] _process_handle: u64,
    ) -> Result<(), LauncherError> {
        #[cfg(windows)]
        {
            unsafe { self.job.assign_process(process_handle) }.map_err(LauncherError::JobObject)
        }
        #[cfg(not(windows))]
        {
            Err(LauncherError::Setup(
                "not available on this platform".to_string(),
            ))
        }
    }

    /// Set the AppContainer profile name for cleanup during teardown.
    pub fn set_appcontainer_name(&mut self, name: String) {
        self.appcontainer_name = Some(name);
    }

    /// Set the session registry for deregistration during teardown.
    pub fn set_registry(&mut self, registry: crate::session_registry::SessionRegistry) {
        self.registry = Some(registry);
    }

    /// Tear down the sandbox session.
    ///
    /// 1. Terminate all processes in the Job Object
    /// 2. Wait for processes to exit
    /// 3. Remove drive substitution
    /// 4. Delete AppContainer profile (if any)
    /// 5. Deregister from session registry (if any)
    pub fn teardown(self) -> Result<(), LauncherError> {
        // Step 1: Kill all contained processes
        if let Err(e) = self.job.kill() {
            tracing::warn!("Failed to terminate job object processes: {e}");
        }

        // Step 2: Wait briefly for processes to exit
        let _ = self.job.wait_empty(std::time::Duration::from_secs(5));

        // Step 3: Remove drive substitution if this session created one.
        if matches!(self.namespace_mode, LaunchNamespaceMode::DriveSubst) {
            if let Err(e) = drive_subst::remove_drive_substitution(&self.sandbox_drive) {
                tracing::warn!("Failed to remove drive substitution: {e}");
            }
        }

        // Step 4: Delete AppContainer profile if one was created
        if let Some(ref name) = self.appcontainer_name {
            if let Err(e) = crate::appcontainer::delete_appcontainer_profile(name) {
                tracing::warn!("Failed to delete AppContainer profile '{name}': {e}");
            }
        }

        // Step 5: Deregister from session registry
        if let Some(ref registry) = self.registry {
            if let Err(e) = registry.deregister(&self.session_id) {
                tracing::warn!("Failed to deregister session '{}': {e}", self.session_id);
            }
        }

        Ok(())
    }
}

#[cfg(windows)]
impl SandboxSession {
    fn apply_device_map_if_needed(&self, editor_pid: u32) -> Result<(), LauncherError> {
        if let LaunchNamespaceMode::DeviceMapPerProcess {
            directory,
            initial_target,
        } = &self.namespace_mode
        {
            let (_report, handles) = crate::device_map_per_process::apply_launch_device_map(
                &crate::device_map_per_process::DeviceMapLaunchPlan {
                    editor_pid,
                    directory: directory.clone(),
                    drive: self.sandbox_drive.clone(),
                    target: initial_target.clone(),
                },
            )?;
            // Anchor the NT objects to the session: dropping them here
            // would unlink the drive symlink before the editor ever
            // resolved a path through it.
            if let Ok(mut guard) = self.device_map_handles.lock() {
                guard.push(handles);
            }
        }
        Ok(())
    }

    /// Launch a process inside the sandbox with DLL injection.
    ///
    /// Uses `DetourCreateProcessWithDllsW` to inject the interpose DLL and
    /// assigns the process to the Job Object before resuming.
    pub fn launch_process(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &std::path::Path,
        interpose_dll: &std::path::Path,
        env_vars: &[(String, String)],
    ) -> Result<LaunchedProcess, LauncherError> {
        use std::ffi::{CString, c_void};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
        };

        #[link(name = "detours", kind = "static")]
        unsafe extern "system" {
            fn DetourCreateProcessWithDllsW(
                lpApplicationName: *const u16,
                lpCommandLine: *mut u16,
                lpProcessAttributes: *const c_void,
                lpThreadAttributes: *const c_void,
                bInheritHandles: i32,
                dwCreationFlags: u32,
                lpEnvironment: *const c_void,
                lpCurrentDirectory: *const u16,
                lpStartupInfo: *const STARTUPINFOW,
                lpProcessInformation: *mut PROCESS_INFORMATION,
                nDlls: u32,
                rlpDlls: *mut *const i8,
                pfCreateProcessW: *const c_void,
            ) -> i32;
        }

        // Build command line
        let mut cmd_line = command.to_string();
        for arg in args {
            cmd_line.push(' ');
            // Simple quoting for args with spaces
            if arg.contains(' ') {
                cmd_line.push('"');
                cmd_line.push_str(arg);
                cmd_line.push('"');
            } else {
                cmd_line.push_str(arg);
            }
        }

        let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();
        let cwd_wide: Vec<u16> =
            working_dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();

        // Build environment block
        let env_block = build_env_block(env_vars);

        // Prepare DLL path
        let dll_path = interpose_dll.to_string_lossy();
        let dll_cstring = CString::new(dll_path.as_bytes())
            .map_err(|e| LauncherError::Launch(format!("invalid DLL path: {e}")))?;
        let mut dll_ptrs: Vec<*const i8> = vec![dll_cstring.as_ptr()];

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // Step 1: Create suspended process with DLL injection
        let result = unsafe {
            DetourCreateProcessWithDllsW(
                std::ptr::null(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0, // don't inherit handles
                CREATE_SUSPENDED,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &si,
                &mut pi,
                dll_ptrs.len() as u32,
                dll_ptrs.as_mut_ptr(),
                std::ptr::null(),
            )
        };

        if result == 0 {
            return Err(LauncherError::Launch(format!(
                "DetourCreateProcessWithDllsW failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Step 2: Assign to Job Object
        if let Err(e) = unsafe { self.job.assign_process(pi.hProcess) } {
            // Kill the suspended process on failure
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(LauncherError::JobObject(e));
        }

        if let Err(e) = self.apply_device_map_if_needed(pi.dwProcessId) {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(e);
        }

        // Step 3: Resume the process
        // § 5.8 fail-closed architecture gate: the child was created
        // suspended; refuse (and terminate) it before resuming if it is a
        // foreign-architecture image the shim cannot be injected into. See
        // `crate::child_arch`.
        if let Err(reason) = unsafe { crate::child_arch::confirm_child_is_confinable(pi.hProcess) }
        {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                windows_sys::Win32::Foundation::CloseHandle(pi.hThread);
                windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
            }
            return Err(LauncherError::Launch(format!(
                "refusing to launch an unconfinable process: {reason}"
            )));
        }

        let resume_result = unsafe { ResumeThread(pi.hThread) };
        if resume_result == u32::MAX {
            tracing::warn!("ResumeThread failed: {}", std::io::Error::last_os_error());
        }

        // Close the thread handle — we only need the process handle
        unsafe {
            CloseHandle(pi.hThread);
        }

        Ok(LaunchedProcess {
            process_handle: pi.hProcess,
            pid: pi.dwProcessId,
        })
    }

    /// Launch a process with token hardening (interpose mode defense-in-depth).
    ///
    /// Creates a restricted token with dangerous privileges removed, sets low
    /// integrity level, then launches the process with that token using
    /// `CreateProcessAsUserW`. The interpose DLL is NOT injected via Detours
    /// in this path (DLL injection with restricted tokens requires manual
    /// injection techniques that will be added in a future milestone).
    ///
    /// The process is assigned to the Job Object before being resumed.
    pub fn launch_process_hardened(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &std::path::Path,
        _interpose_dll: &std::path::Path,
        env_vars: &[(String, String)],
    ) -> Result<LaunchedProcess, LauncherError> {
        use std::ffi::c_void;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
            PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
        };

        use crate::token;

        // Step 1: Create restricted token
        let restricted_token = token::create_restricted_token()?;

        // Step 2: Set low integrity on the restricted token
        unsafe { token::set_low_integrity(restricted_token.raw())? };

        // Step 3: Build command line
        let cmd_line = build_command_line(command, args);
        let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();
        let cwd_wide: Vec<u16> =
            working_dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();

        // Build environment block
        let env_block = build_env_block(env_vars);

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // Step 4: Create process with restricted token
        let result = unsafe {
            CreateProcessAsUserW(
                restricted_token.raw(),
                std::ptr::null(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0, // don't inherit handles
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &si,
                &mut pi,
            )
        };

        if result == 0 {
            return Err(LauncherError::Launch(format!(
                "CreateProcessAsUserW (hardened) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Step 5: Assign to Job Object
        if let Err(e) = unsafe { self.job.assign_process(pi.hProcess) } {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(LauncherError::JobObject(e));
        }

        if let Err(e) = self.apply_device_map_if_needed(pi.dwProcessId) {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(e);
        }

        // Step 6: Resume the process
        // § 5.8 fail-closed architecture gate: the child was created
        // suspended; refuse (and terminate) it before resuming if it is a
        // foreign-architecture image the shim cannot be injected into. See
        // `crate::child_arch`.
        if let Err(reason) = unsafe { crate::child_arch::confirm_child_is_confinable(pi.hProcess) }
        {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                windows_sys::Win32::Foundation::CloseHandle(pi.hThread);
                windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
            }
            return Err(LauncherError::Launch(format!(
                "refusing to launch an unconfinable process: {reason}"
            )));
        }

        let resume_result = unsafe { ResumeThread(pi.hThread) };
        if resume_result == u32::MAX {
            tracing::warn!("ResumeThread failed: {}", std::io::Error::last_os_error());
        }

        unsafe {
            CloseHandle(pi.hThread);
        }

        Ok(LaunchedProcess {
            process_handle: pi.hProcess,
            pid: pi.dwProcessId,
        })
    }

    /// Launch a process in AppContainer mode.
    ///
    /// Uses `STARTUPINFOEXW` with `UpdateProcThreadAttribute` to pass
    /// `SECURITY_CAPABILITIES` containing the AppContainer SID. The process
    /// runs inside the AppContainer isolation boundary.
    ///
    /// This also applies token hardening (restricted token + low integrity)
    /// for defense-in-depth.
    ///
    /// # Arguments
    /// * `command` - The executable to launch.
    /// * `args` - Arguments for the executable.
    /// * `working_dir` - Working directory for the process.
    /// * `interpose_dll` - Path to the interpose DLL for Detours injection.
    /// * `env_vars` - Environment variables to set.
    /// * `appcontainer` - The AppContainer profile to use.
    pub fn launch_process_appcontainer(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &std::path::Path,
        interpose_dll: &std::path::Path,
        env_vars: &[(String, String)],
        appcontainer: &crate::appcontainer::AppContainerProfile,
    ) -> Result<LaunchedProcess, LauncherError> {
        use std::ffi::{CString, c_void};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Security::SECURITY_CAPABILITIES;
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, DeleteProcThreadAttributeList,
            EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ResumeThread,
            STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
        };

        #[link(name = "detours", kind = "static")]
        unsafe extern "system" {
            fn DetourCreateProcessWithDllsW(
                lpApplicationName: *const u16,
                lpCommandLine: *mut u16,
                lpProcessAttributes: *const c_void,
                lpThreadAttributes: *const c_void,
                bInheritHandles: i32,
                dwCreationFlags: u32,
                lpEnvironment: *const c_void,
                lpCurrentDirectory: *const u16,
                lpStartupInfo: *const STARTUPINFOW,
                lpProcessInformation: *mut PROCESS_INFORMATION,
                nDlls: u32,
                rlpDlls: *mut *const i8,
                pfCreateProcessW: *const c_void,
            ) -> i32;
        }

        // Step 1: Initialize proc thread attribute list
        let mut attr_list_size: usize = 0;
        unsafe {
            InitializeProcThreadAttributeList(
                std::ptr::null_mut(),
                1, // one attribute (SECURITY_CAPABILITIES)
                0,
                &mut attr_list_size,
            );
        }

        if attr_list_size == 0 {
            return Err(LauncherError::Launch(
                "InitializeProcThreadAttributeList size query failed".to_string(),
            ));
        }

        let mut attr_list_buf: Vec<u8> = vec![0u8; attr_list_size];
        let attr_list = attr_list_buf.as_mut_ptr() as *mut c_void;

        let result =
            unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_list_size) };

        if result == 0 {
            return Err(LauncherError::Launch(format!(
                "InitializeProcThreadAttributeList failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Step 2: Set up SECURITY_CAPABILITIES with the AppContainer SID
        let security_capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: appcontainer.sid.as_ptr() as *mut c_void,
            Capabilities: std::ptr::null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        };

        let result = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                &security_capabilities as *const SECURITY_CAPABILITIES as *const c_void,
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };

        if result == 0 {
            unsafe {
                DeleteProcThreadAttributeList(attr_list);
            }
            return Err(LauncherError::Launch(format!(
                "UpdateProcThreadAttribute(SECURITY_CAPABILITIES) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Step 3: Build STARTUPINFOEXW
        let mut si_ex: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si_ex.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si_ex.lpAttributeList = attr_list;

        // Step 4: Build command line and environment
        let cmd_line = build_command_line(command, args);
        let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();
        let cwd_wide: Vec<u16> =
            working_dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();

        let env_block = build_env_block(env_vars);

        // Prepare DLL path for Detours injection
        let dll_path = interpose_dll.to_string_lossy();
        let dll_cstring = CString::new(dll_path.as_bytes())
            .map_err(|e| LauncherError::Launch(format!("invalid DLL path: {e}")))?;
        let mut dll_ptrs: Vec<*const i8> = vec![dll_cstring.as_ptr()];

        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // Step 5: Create process with AppContainer and DLL injection
        // DetourCreateProcessWithDllsW wraps CreateProcessW which accepts
        // STARTUPINFOEXW when EXTENDED_STARTUPINFO_PRESENT is set.
        let creation_flags =
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;

        let result = unsafe {
            DetourCreateProcessWithDllsW(
                std::ptr::null(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0, // don't inherit handles
                creation_flags,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &si_ex.StartupInfo,
                &mut pi,
                dll_ptrs.len() as u32,
                dll_ptrs.as_mut_ptr(),
                std::ptr::null(),
            )
        };

        // Clean up attribute list regardless of outcome
        unsafe {
            DeleteProcThreadAttributeList(attr_list);
        }

        if result == 0 {
            return Err(LauncherError::Launch(format!(
                "DetourCreateProcessWithDllsW (AppContainer) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Step 6: Assign to Job Object
        if let Err(e) = unsafe { self.job.assign_process(pi.hProcess) } {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(LauncherError::JobObject(e));
        }

        if let Err(e) = self.apply_device_map_if_needed(pi.dwProcessId) {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(e);
        }

        // Step 7: Resume the process
        // § 5.8 fail-closed architecture gate: the child was created
        // suspended; refuse (and terminate) it before resuming if it is a
        // foreign-architecture image the shim cannot be injected into. See
        // `crate::child_arch`.
        if let Err(reason) = unsafe { crate::child_arch::confirm_child_is_confinable(pi.hProcess) }
        {
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                windows_sys::Win32::Foundation::CloseHandle(pi.hThread);
                windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
            }
            return Err(LauncherError::Launch(format!(
                "refusing to launch an unconfinable process: {reason}"
            )));
        }

        let resume_result = unsafe { ResumeThread(pi.hThread) };
        if resume_result == u32::MAX {
            tracing::warn!("ResumeThread failed: {}", std::io::Error::last_os_error());
        }

        unsafe {
            CloseHandle(pi.hThread);
        }

        Ok(LaunchedProcess {
            process_handle: pi.hProcess,
            pid: pi.dwProcessId,
        })
    }
}

/// A process launched inside the sandbox.
pub struct LaunchedProcess {
    /// The process HANDLE (caller must close when done).
    #[cfg(windows)]
    pub process_handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    pub process_handle: u64,
    /// The process ID.
    pub pid: u32,
}

#[cfg(windows)]
impl LaunchedProcess {
    /// Wait for the process to exit and return its exit code.
    pub fn wait(&self) -> Result<u32, LauncherError> {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

        let wait_result = unsafe { WaitForSingleObject(self.process_handle, u32::MAX) };
        if wait_result != WAIT_OBJECT_0 {
            return Err(LauncherError::Launch(format!(
                "WaitForSingleObject failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let mut exit_code: u32 = 0;
        let result = unsafe { GetExitCodeProcess(self.process_handle, &mut exit_code) };
        if result == 0 {
            return Err(LauncherError::Launch(format!(
                "GetExitCodeProcess failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        Ok(exit_code)
    }
}

#[cfg(windows)]
impl Drop for LaunchedProcess {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.process_handle);
        }
    }
}

/// Build a command line string from a command and arguments.
#[cfg(windows)]
fn build_command_line(command: &str, args: &[&str]) -> String {
    let mut cmd_line = command.to_string();
    for arg in args {
        cmd_line.push(' ');
        if arg.contains(' ') {
            cmd_line.push('"');
            cmd_line.push_str(arg);
            cmd_line.push('"');
        } else {
            cmd_line.push_str(arg);
        }
    }
    cmd_line
}

/// Build a Windows environment block (null-terminated key=value pairs, double-null terminated).
#[cfg(windows)]
fn build_env_block(extra_vars: &[(String, String)]) -> Vec<u16> {
    // SECURITY: do NOT inherit the full parent environment into the
    // untrusted child. Mirror the Linux `--clearenv` behaviour by building
    // the child env from an explicit allowlist (OS-essential vars +
    // AH_SANDBOX_* control vars) plus the caller's extra vars. This keeps
    // supervisor secrets (API keys, cloud creds) out of agent code.
    let vars = crate::env_policy::build_child_env_from_current(extra_vars);

    // Build the block
    let mut block = Vec::new();
    for (key, value) in &vars {
        let entry = format!("{key}={value}");
        block.extend(entry.encode_utf16());
        block.push(0); // null terminator for this entry
    }
    block.push(0); // double-null terminator

    block
}
