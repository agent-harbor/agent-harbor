// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows sandbox provider for Agent Harbor.
//!
//! Provides sandbox isolation on Windows using:
//! - **Job Objects**: Process containment with atomic cleanup (`KILL_ON_JOB_CLOSE`)
//! - **Drive substitution**: Virtual drive letter mapping via `DefineDosDevice`
//! - **Detours DLL injection**: Interpose DLL for FS/network/process isolation
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────┐
//! │         Windows Sandbox Session             │
//! ├────────────┬──────────┬─────────────────────┤
//! │ AgentFS    │  Drive   │  Sandbox Interpose  │
//! │ WinFSP     │  Subst   │  DLL (Detours)      │
//! │ Host       │          │                     │
//! │  Z:\       │  S: →    │  • FS path rewrite  │
//! │  branches\ │  Z:\br\  │  • Network isolation│
//! │  overlay   │  default │  • Process isolation│
//! ├────────────┴──────────┴─────────────────────┤
//! │        Job Object Container                 │
//! │   (KILL_ON_JOB_CLOSE, resource limits)      │
//! └─────────────────────────────────────────────┘
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod appcontainer;
pub mod cache_paths;
pub mod conpty;
pub mod drive_subst;
pub mod job_object;
pub mod launcher;
pub mod orphan_cleanup;
pub mod path_classifier;
pub mod policy;
pub mod process_security;
pub mod session_registry;
pub mod supervisor;
pub mod token;
pub mod virtualization;
pub mod wfp;

use ah_sandbox::{SandboxConfig, SandboxProvider, SandboxResult};
use async_trait::async_trait;

/// Windows sandbox provider using Job Objects, drive substitution, and DLL injection.
pub struct WindowsSandboxProvider {
    /// Path to the interpose DLL.
    interpose_dll_path: Option<std::path::PathBuf>,
}

impl WindowsSandboxProvider {
    /// Create a new Windows sandbox provider.
    pub fn new() -> Self {
        Self {
            interpose_dll_path: None,
        }
    }

    /// Create a provider with a specific interpose DLL path.
    pub fn with_dll(dll_path: std::path::PathBuf) -> Self {
        Self {
            interpose_dll_path: Some(dll_path),
        }
    }

    /// Find the interpose DLL next to the current executable.
    fn find_interpose_dll(&self) -> Option<std::path::PathBuf> {
        if let Some(ref path) = self.interpose_dll_path {
            if path.exists() {
                return Some(path.clone());
            }
        }

        // Look next to the current executable
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let dll = dir.join("ah_sandbox_interpose_shim.dll");
                if dll.exists() {
                    return Some(dll);
                }
            }
        }

        None
    }
}

impl Default for WindowsSandboxProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// Run a command inside a Job Object container and return its exit code.
///
/// This is the low-level entry point for CLI sandbox integration. It:
/// 1. Creates a Job Object with `KILL_ON_JOB_CLOSE`
/// 2. Spawns the process suspended via `CreateProcessW`
/// 3. Assigns it to the Job Object
/// 4. Resumes and waits for completion
///
/// On non-Windows platforms, returns an error.
pub fn run_in_job_object(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
) -> Result<i32, String> {
    if command.is_empty() {
        return Err("No command specified".to_string());
    }

    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, GetExitCodeProcess, ResumeThread, TerminateProcess,
            WaitForSingleObject, CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
        };

        let session_id = format!("cli-{}", std::process::id());
        let job_name = format!("ah-sandbox-{}", session_id);
        let job_config = job_object::JobObjectConfig::default();
        let job = job_object::JobObjectContainer::create(&job_name, &job_config)
            .map_err(|e| format!("Failed to create Job Object: {e}"))?;

        // Build command line string
        let mut cmd_line = String::new();
        for (i, arg) in command.iter().enumerate() {
            if i > 0 {
                cmd_line.push(' ');
            }
            if arg.contains(' ') || arg.contains('"') {
                cmd_line.push('"');
                cmd_line.push_str(&arg.replace('"', "\\\""));
                cmd_line.push('"');
            } else {
                cmd_line.push_str(arg);
            }
        }

        let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();

        let cwd_wide: Vec<u16> = working_dir
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // Build sorted environment block
        let mut sorted_env: Vec<(String, String)> = env_vars.to_vec();
        sorted_env.sort_by(|(a, _), (b, _)| a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase()));

        let mut env_block: Vec<u16> = Vec::new();
        for (key, value) in &sorted_env {
            let entry = format!("{key}={value}");
            env_block.extend(entry.encode_utf16());
            env_block.push(0);
        }
        env_block.push(0);

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        let create_flags = CREATE_SUSPENDED | 0x00000400; // CREATE_UNICODE_ENVIRONMENT
        let result = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                create_flags,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &si,
                &mut pi,
            )
        };

        if result == 0 {
            return Err(format!(
                "CreateProcessW failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        if let Err(e) = job.assign_process(pi.hProcess) {
            unsafe {
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(format!("Failed to assign to Job Object: {e}"));
        }

        unsafe {
            ResumeThread(pi.hThread);
            CloseHandle(pi.hThread);
        }

        let wait_result = unsafe { WaitForSingleObject(pi.hProcess, u32::MAX) };

        let exit_code = if wait_result == 0 {
            let mut code: u32 = 0;
            unsafe {
                GetExitCodeProcess(pi.hProcess, &mut code);
            }
            code as i32
        } else {
            -1
        };

        unsafe {
            CloseHandle(pi.hProcess);
        }

        Ok(exit_code)
    }

    #[cfg(not(windows))]
    {
        let _ = (working_dir, env_vars);
        Err("Job Objects are only available on Windows".to_string())
    }
}

#[async_trait]
impl SandboxProvider for WindowsSandboxProvider {
    async fn execute(&self, config: &SandboxConfig) -> ah_sandbox::Result<SandboxResult> {
        if config.command.is_empty() {
            return Err(ah_sandbox::Error::execution("No command specified"));
        }

        let session_id = format!("provider-{}", std::process::id());
        let job_name = format!("ah-sandbox-{}", session_id);

        #[cfg(windows)]
        {
            use std::ffi::c_void;
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                CreateProcessW, GetExitCodeProcess, ResumeThread, WaitForSingleObject,
                CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
            };

            let job_config = job_object::JobObjectConfig::default();
            let job = job_object::JobObjectContainer::create(&job_name, &job_config)
                .map_err(|e| ah_sandbox::Error::setup(format!("Failed to create Job Object: {e}")))?;

            // Build command line string
            let mut cmd_line = String::new();
            for (i, arg) in config.command.iter().enumerate() {
                if i > 0 {
                    cmd_line.push(' ');
                }
                if arg.contains(' ') || arg.contains('"') {
                    cmd_line.push('"');
                    cmd_line.push_str(&arg.replace('"', "\\\""));
                    cmd_line.push('"');
                } else {
                    cmd_line.push_str(arg);
                }
            }

            let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();

            let cwd = config
                .working_dir
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new("."));
            let cwd_wide: Vec<u16> = cwd
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            // Build environment block
            let mut env_vars: Vec<(String, String)> = std::env::vars().collect();
            for (key, value) in &config.env {
                env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
                env_vars.push((key.clone(), value.clone()));
            }
            if let Some(ref dll_path) = self.find_interpose_dll() {
                env_vars.push((
                    "AH_SANDBOX_INTERPOSE_DLL".to_string(),
                    dll_path.to_string_lossy().to_string(),
                ));
                env_vars.push(("AH_SANDBOX_SESSION_ID".to_string(), session_id.clone()));
            }
            env_vars.sort_by(|(a, _), (b, _)| a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase()));

            let mut env_block: Vec<u16> = Vec::new();
            for (key, value) in &env_vars {
                let entry = format!("{key}={value}");
                env_block.extend(entry.encode_utf16());
                env_block.push(0);
            }
            env_block.push(0);

            let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            let create_flags = CREATE_SUSPENDED | 0x00000400; // CREATE_UNICODE_ENVIRONMENT
            let result = unsafe {
                CreateProcessW(
                    std::ptr::null(),
                    cmd_wide.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    create_flags,
                    env_block.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &si,
                    &mut pi,
                )
            };

            if result == 0 {
                return Err(ah_sandbox::Error::execution(format!(
                    "CreateProcessW failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            // Assign to Job Object before resuming
            if let Err(e) = job.assign_process(pi.hProcess) {
                unsafe {
                    windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                    CloseHandle(pi.hProcess);
                    CloseHandle(pi.hThread);
                }
                return Err(ah_sandbox::Error::setup(format!(
                    "Failed to assign to Job Object: {e}"
                )));
            }

            unsafe {
                ResumeThread(pi.hThread);
                CloseHandle(pi.hThread);
            }

            // Wait for process to complete
            let wait_result = unsafe { WaitForSingleObject(pi.hProcess, u32::MAX) };

            let exit_code = if wait_result == 0 {
                // WAIT_OBJECT_0
                let mut code: u32 = 0;
                unsafe {
                    GetExitCodeProcess(pi.hProcess, &mut code);
                }
                code as i32
            } else {
                -1
            };

            unsafe {
                CloseHandle(pi.hProcess);
            }

            Ok(SandboxResult {
                exit_code,
                success: exit_code == 0,
            })
        }

        #[cfg(not(windows))]
        {
            let _ = (job_name, session_id);
            Err(ah_sandbox::Error::UnsupportedPlatform {
                platform: "non-windows".to_string(),
            })
        }
    }

    fn is_available() -> bool
    where
        Self: Sized,
    {
        cfg!(target_os = "windows")
    }
}
