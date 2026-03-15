// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Job Object creation and management for Windows process containment.
//!
//! Wraps Windows Job Objects to provide:
//! - `KILL_ON_JOB_CLOSE`: Atomic cleanup when the Job Object handle is closed
//! - `ACTIVE_PROCESS_LIMIT`: Maximum number of processes in the job
//! - `PROCESS_MEMORY_LIMIT`: Per-process memory limit
//!
//! Race-free process spawning:
//! 1. `CreateProcessW` with `CREATE_SUSPENDED`
//! 2. `AssignProcessToJobObject`
//! 3. `ResumeThread`

#![deny(clippy::unwrap_used, clippy::expect_used)]

#[cfg(windows)]
mod windows_impl {
    use ah_proc_contain::{ContainError, ContainerId, ContainedProcess};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
        JobObjectExtendedLimitInformation, QueryInformationJobObject,
        SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };

    /// Configuration for a Job Object container.
    #[derive(Debug, Clone)]
    pub struct JobObjectConfig {
        /// Maximum number of active processes (0 = unlimited).
        pub active_process_limit: u32,
        /// Per-process memory limit in bytes (0 = unlimited).
        pub process_memory_limit: usize,
    }

    impl Default for JobObjectConfig {
        fn default() -> Self {
            Self {
                active_process_limit: 0,
                process_memory_limit: 0,
            }
        }
    }

    /// A Windows Job Object container for process containment.
    pub struct JobObjectContainer {
        handle: HANDLE,
        id: String,
        destroyed: AtomicBool,
    }

    // SAFETY: Job Object handles can be used across threads.
    unsafe impl Send for JobObjectContainer {}
    unsafe impl Sync for JobObjectContainer {}

    impl JobObjectContainer {
        /// Create a new Job Object with the given configuration.
        pub fn create(name: &str, config: &JobObjectConfig) -> Result<Self, ContainError> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };

            if handle.is_null() {
                return Err(ContainError::spawn_failed(format!(
                    "CreateJobObjectW failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let container = Self {
                handle,
                id: name.to_string(),
                destroyed: AtomicBool::new(false),
            };

            // Configure limits
            container.configure_limits(config)?;

            Ok(container)
        }

        fn configure_limits(&self, config: &JobObjectConfig) -> Result<(), ContainError> {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };

            // Always set KILL_ON_JOB_CLOSE for atomic cleanup
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            if config.active_process_limit > 0 {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                info.BasicLimitInformation.ActiveProcessLimit = config.active_process_limit;
            }

            if config.process_memory_limit > 0 {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                info.ProcessMemoryLimit = config.process_memory_limit;
            }

            let result = unsafe {
                SetInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };

            if result == 0 {
                return Err(ContainError::IoError(format!(
                    "SetInformationJobObject failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            Ok(())
        }

        /// Assign a process to this Job Object.
        ///
        /// The process should be created with `CREATE_SUSPENDED` and assigned
        /// before resuming to prevent race conditions.
        pub fn assign_process(&self, process_handle: HANDLE) -> Result<(), ContainError> {
            if self.destroyed.load(Ordering::Acquire) {
                return Err(ContainError::AlreadyDestroyed);
            }

            let result = unsafe { AssignProcessToJobObject(self.handle, process_handle) };

            if result == 0 {
                return Err(ContainError::IoError(format!(
                    "AssignProcessToJobObject failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            Ok(())
        }

        /// Check if a process is in this Job Object.
        pub fn is_process_in_job(&self, process_handle: HANDLE) -> bool {
            let mut result: i32 = 0;
            let ok = unsafe { IsProcessInJob(process_handle, self.handle, &mut result) };
            ok != 0 && result != 0
        }

        /// Get the raw Job Object handle.
        pub fn handle(&self) -> HANDLE {
            self.handle
        }

        /// Get the number of active processes in the job.
        pub fn active_process_count(&self) -> Result<u32, ContainError> {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned: u32 = 0;

            let result = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    0, // JobObjectBasicAccountingInformation
                    &mut info as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    &mut returned,
                )
            };

            if result == 0 {
                return Err(ContainError::IoError(format!(
                    "QueryInformationJobObject failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            Ok(info.ActiveProcesses)
        }
    }

    impl ContainedProcess for JobObjectContainer {
        fn id(&self) -> ContainerId {
            ContainerId::new(&self.id)
        }

        fn list_pids(&self) -> Result<Vec<u32>, ContainError> {
            // Windows doesn't have a direct API to list PIDs in a Job Object
            // without using undocumented NtQueryInformationJobObject.
            // Return active process count info instead.
            // A more complete implementation would use
            // QueryInformationJobObject with JobObjectBasicProcessIdList.
            #[repr(C)]
            struct JobObjectBasicProcessIdList {
                number_of_assigned_processes: u32,
                number_of_process_ids_in_list: u32,
                process_id_list: [usize; 256],
            }

            let mut list: JobObjectBasicProcessIdList = unsafe { std::mem::zeroed() };
            let mut returned: u32 = 0;

            let result = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    3, // JobObjectBasicProcessIdList
                    &mut list as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<JobObjectBasicProcessIdList>() as u32,
                    &mut returned,
                )
            };

            if result == 0 {
                return Err(ContainError::IoError(format!(
                    "QueryInformationJobObject(ProcessIdList) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let count = list.number_of_process_ids_in_list as usize;
            let pids: Vec<u32> = list.process_id_list[..count]
                .iter()
                .map(|&pid| pid as u32)
                .collect();

            Ok(pids)
        }

        fn freeze(&self) -> Result<(), ContainError> {
            // Windows Job Objects don't natively support freeze.
            // Could enumerate and SuspendThread each thread, but that's partial.
            Err(ContainError::FreezeNotSupported)
        }

        fn thaw(&self) -> Result<(), ContainError> {
            Err(ContainError::FreezeNotSupported)
        }

        fn kill(&self) -> Result<(), ContainError> {
            if self.destroyed.load(Ordering::Acquire) {
                return Err(ContainError::AlreadyDestroyed);
            }

            let result = unsafe { TerminateJobObject(self.handle, 1) };
            if result == 0 {
                return Err(ContainError::IoError(format!(
                    "TerminateJobObject failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            Ok(())
        }

        fn wait_empty(&self, timeout: Duration) -> Result<bool, ContainError> {
            let start = std::time::Instant::now();
            let poll_interval = Duration::from_millis(50);

            loop {
                match self.active_process_count() {
                    Ok(0) => return Ok(true),
                    Ok(_) => {}
                    Err(e) if e.is_gone() => return Ok(true),
                    Err(e) => return Err(e),
                }

                if start.elapsed() >= timeout {
                    return Ok(false);
                }

                std::thread::sleep(poll_interval);
            }
        }
    }

    impl Drop for JobObjectContainer {
        fn drop(&mut self) {
            if !self.destroyed.swap(true, Ordering::AcqRel) {
                // KILL_ON_JOB_CLOSE ensures all processes are terminated
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::*;

// Stub for non-Windows platforms
#[cfg(not(windows))]
pub struct JobObjectContainer;

#[cfg(not(windows))]
#[derive(Debug, Clone, Default)]
pub struct JobObjectConfig {
    pub active_process_limit: u32,
    pub process_memory_limit: usize,
}

#[cfg(not(windows))]
impl JobObjectContainer {
    pub fn create(
        _name: &str,
        _config: &JobObjectConfig,
    ) -> Result<Self, ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }
}
