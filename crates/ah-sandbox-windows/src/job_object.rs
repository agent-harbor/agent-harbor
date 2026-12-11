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
    use ah_proc_contain::{ContainError, ContainedProcess, ContainerId};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };

    /// CPU rate control information class for `SetInformationJobObject`.
    const JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION_CLASS: i32 = 15;

    /// Enable CPU rate control.
    const JOB_OBJECT_CPU_RATE_CONTROL_ENABLE: u32 = 0x1;
    /// Use weight-based CPU scheduling.
    const JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED: u32 = 0x2;
    /// Enforce a hard cap on CPU rate.
    const JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP: u32 = 0x4;

    /// Basic and I/O accounting information class for `QueryInformationJobObject`.
    const JOB_OBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION_CLASS: i32 = 8;

    /// Layout matching `JOBOBJECT_CPU_RATE_CONTROL_INFORMATION`.
    #[repr(C)]
    struct CpuRateControlInformation {
        control_flags: u32,
        value: u32,
    }

    /// Layout matching `JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct BasicAndIoAccountingInformation {
        // JOBOBJECT_BASIC_ACCOUNTING_INFORMATION fields
        total_user_time: i64,
        total_kernel_time: i64,
        this_period_total_user_time: i64,
        this_period_total_kernel_time: i64,
        total_page_fault_count: u32,
        total_processes: u32,
        active_processes: u32,
        total_terminated_processes: u32,
        // IO_COUNTERS fields
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    /// CPU rate limiting mode for a Job Object.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum CpuRateLimit {
        /// Hard CPU rate limit as percentage (1-100).
        HardCap(u32),
        /// CPU weight (1-9, where 5 is normal priority).
        Weight(u32),
    }

    /// Resource usage metrics for a Job Object.
    #[derive(Debug, Clone, Default)]
    pub struct JobMetrics {
        /// Number of currently active processes.
        pub active_processes: u32,
        /// Total number of processes that have ever been part of the job.
        pub total_processes: u32,
        /// Total user-mode CPU time in 100-nanosecond intervals.
        pub total_user_time_100ns: u64,
        /// Total kernel-mode CPU time in 100-nanosecond intervals.
        pub total_kernel_time_100ns: u64,
        /// Total number of read I/O operations.
        pub read_operations: u64,
        /// Total number of write I/O operations.
        pub write_operations: u64,
        /// Total bytes read.
        pub read_bytes: u64,
        /// Total bytes written.
        pub write_bytes: u64,
        /// Peak memory usage of any single process in the job (bytes).
        pub peak_process_memory: usize,
        /// Peak memory usage of the job as a whole (bytes).
        pub peak_job_memory: usize,
    }

    /// Configuration for a Job Object container.
    #[derive(Debug, Clone, Default)]
    pub struct JobObjectConfig {
        /// Maximum number of active processes (0 = unlimited).
        pub active_process_limit: u32,
        /// Per-process memory limit in bytes (0 = unlimited).
        pub process_memory_limit: usize,
        /// CPU rate limiting mode (None = no limit).
        pub cpu_rate: Option<CpuRateLimit>,
        /// Set `JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION`: a member that
        /// raises an unhandled SEH exception (an access violation, a stack
        /// overflow) is terminated with the exception code as its exit
        /// status, without Windows Error Reporting being invoked, so no WER
        /// dump of its memory is written. The job also forces
        /// `SEM_NOGPFAULTERRORBOX` into each member's error mode, which a
        /// member can clear again; the termination in
        /// `UnhandledExceptionFilter` it cannot undo (measured on Windows 11,
        /// FSA2w W4). It does not cover a fail-fast termination
        /// (`__fastfail`, heap corruption) once a member cleared that error
        /// mode: those never reach `UnhandledExceptionFilter`.
        /// <https://learn.microsoft.com/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information>
        pub die_on_unhandled_exception: bool,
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

        /// Create a Job Object that the kernel knows by `name`, so the user's
        /// daemon can recognize the sandbox's processes by membership when the
        /// launcher claims the sandbox (`specs/Sandbox-Profiles.md` SBP-AREQ7;
        /// the launcher names it `ah-sandbox-<session>`). The name lives in
        /// the creating session's namespace (`Local\`).
        ///
        /// A job of that name that already exists is refused rather than
        /// joined: `CreateJobObjectW` would otherwise return the existing
        /// object, and a process that created it first would then own the
        /// sandbox's container.
        /// <https://learn.microsoft.com/windows/win32/api/jobapi2/nf-jobapi2-createjobobjectw>
        pub fn create_named(name: &str, config: &JobObjectConfig) -> Result<Self, ContainError> {
            use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is NUL-terminated and outlives the call.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), wide.as_ptr()) };
            if handle.is_null() {
                return Err(ContainError::spawn_failed(format!(
                    "CreateJobObjectW({name}) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            // SAFETY: plain call, read right after the creating call.
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                // SAFETY: the handle this call returned; not kept.
                unsafe { CloseHandle(handle) };
                return Err(ContainError::spawn_failed(format!(
                    "a job object named {name} already exists; refusing to join it"
                )));
            }
            let container = Self {
                handle,
                id: name.to_string(),
                destroyed: AtomicBool::new(false),
            };
            container.configure_limits(config)?;
            Ok(container)
        }

        fn configure_limits(&self, config: &JobObjectConfig) -> Result<(), ContainError> {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };

            // Always set KILL_ON_JOB_CLOSE for atomic cleanup
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            if config.die_on_unhandled_exception {
                info.BasicLimitInformation.LimitFlags |=
                    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            }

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

            // Apply CPU rate control if configured
            if let Some(ref cpu_rate) = config.cpu_rate {
                let (flags, value) = match cpu_rate {
                    CpuRateLimit::HardCap(pct) => {
                        let clamped = (*pct).clamp(1, 100);
                        (
                            JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                                | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                            clamped * 100, // percentage * 100 (e.g., 50% = 5000)
                        )
                    }
                    CpuRateLimit::Weight(w) => {
                        let clamped = (*w).clamp(1, 9);
                        (
                            JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                                | JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED,
                            clamped,
                        )
                    }
                };

                let cpu_info = CpuRateControlInformation {
                    control_flags: flags,
                    value,
                };

                let result = unsafe {
                    SetInformationJobObject(
                        self.handle,
                        JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION_CLASS,
                        &cpu_info as *const _ as *const std::ffi::c_void,
                        std::mem::size_of::<CpuRateControlInformation>() as u32,
                    )
                };

                if result == 0 {
                    return Err(ContainError::IoError(format!(
                        "SetInformationJobObject(CpuRateControl) failed: {}",
                        std::io::Error::last_os_error()
                    )));
                }
            }

            Ok(())
        }

        /// Assign a process to this Job Object.
        ///
        /// The process should be created with `CREATE_SUSPENDED` and assigned
        /// before resuming to prevent race conditions.
        ///
        /// # Safety
        /// `process_handle` must be a valid process handle that remains open for
        /// the duration of this call.
        pub unsafe fn assign_process(&self, process_handle: HANDLE) -> Result<(), ContainError> {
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
        ///
        /// # Safety
        /// `process_handle` must be a valid process handle that remains open for
        /// the duration of this call.
        pub unsafe fn is_process_in_job(&self, process_handle: HANDLE) -> bool {
            let mut result: i32 = 0;
            let ok = unsafe { IsProcessInJob(process_handle, self.handle, &mut result) };
            ok != 0 && result != 0
        }

        /// Get the raw Job Object handle.
        pub fn handle(&self) -> HANDLE {
            self.handle
        }

        /// Terminate every process in the job and wait (up to `timeout`)
        /// until each one has fully exited. Returns `Ok(true)` when every
        /// member is gone.
        ///
        /// `KILL_ON_JOB_CLOSE` alone is not enough for callers that clean up
        /// after the job: closing the handle *starts* termination and returns
        /// immediately, so a process of the tree can still hold files open
        /// — e.g. inside an AgentHarborFS session backstore, where a handle
        /// opened without `FILE_SHARE_DELETE` makes the backstore's removal
        /// fail.
        ///
        /// Nor is waiting for the job's active-process count to reach zero:
        /// a process leaves the job's accounting early in its exit, *before*
        /// its handle table is run down (observed in
        /// `tests/job_drain.rs`: a count-based wait returned within 180 ms
        /// while a just-terminated member still held a file open). What does wait for
        /// the handles is the **process object** itself, which is signalled
        /// only after rundown. So every member is pinned by handle *before*
        /// termination, each handle is checked with `IsProcessInJob` (a PID
        /// recycled between listing and opening belongs to some other
        /// process and is not in this job), and those handles are waited on.
        pub fn terminate_and_wait_empty(&self, timeout: Duration) -> Result<bool, ContainError> {
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                WaitForSingleObject,
            };

            let mut members: Vec<HANDLE> = Vec::new();
            for pid in self.list_pids().unwrap_or_default() {
                let handle = unsafe {
                    OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        0,
                        pid,
                    )
                };
                if handle.is_null() {
                    continue;
                }
                if unsafe { self.is_process_in_job(handle) } {
                    members.push(handle);
                } else {
                    unsafe { CloseHandle(handle) };
                }
            }

            let result = unsafe { TerminateJobObject(self.handle, 1) };
            let terminate_error = (result == 0).then(std::io::Error::last_os_error);

            let deadline = std::time::Instant::now() + timeout;
            let mut all_exited = true;
            for handle in members {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let waited = unsafe {
                    WaitForSingleObject(handle, remaining.as_millis().min(u32::MAX as u128) as u32)
                };
                all_exited &= waited == WAIT_OBJECT_0;
                unsafe { CloseHandle(handle) };
            }
            if let Some(error) = terminate_error {
                return Err(ContainError::IoError(format!(
                    "TerminateJobObject failed: {error}"
                )));
            }
            // Members that were created after the snapshot were killed too;
            // make sure none of them is still counted.
            loop {
                if self.active_process_count()? == 0 {
                    return Ok(all_exited);
                }
                if std::time::Instant::now() >= deadline {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// Get the number of active processes in the job.
        pub fn active_process_count(&self) -> Result<u32, ContainError> {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned: u32 = 0;

            // `JobObjectBasicAccountingInformation` is information class 1,
            // not 0: with 0 the query failed with ERROR_INVALID_PARAMETER on
            // every call, so `wait_empty` returned an error immediately
            // instead of waiting, and its only caller ignored the result.
            // <https://learn.microsoft.com/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject>
            let result = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicAccountingInformation,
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

    impl JobObjectContainer {
        /// Query resource usage metrics for this Job Object.
        ///
        /// Returns accounting and I/O statistics for all processes in the job.
        pub fn query_metrics(&self) -> Result<JobMetrics, ContainError> {
            if self.destroyed.load(Ordering::Acquire) {
                return Err(ContainError::AlreadyDestroyed);
            }

            // Query basic + I/O accounting information
            let mut acct_info: BasicAndIoAccountingInformation = Default::default();
            let mut returned: u32 = 0;

            let result = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JOB_OBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION_CLASS,
                    &mut acct_info as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<BasicAndIoAccountingInformation>() as u32,
                    &mut returned,
                )
            };

            if result == 0 {
                return Err(ContainError::IoError(format!(
                    "QueryInformationJobObject(BasicAndIoAccounting) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            // Query extended limit information for peak memory stats
            let mut ext_info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned2: u32 = 0;

            let result2 = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    &mut ext_info as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    &mut returned2,
                )
            };

            let (peak_process_memory, peak_job_memory) = if result2 != 0 {
                (ext_info.PeakProcessMemoryUsed, ext_info.PeakJobMemoryUsed)
            } else {
                (0, 0)
            };

            Ok(JobMetrics {
                active_processes: acct_info.active_processes,
                total_processes: acct_info.total_processes,
                total_user_time_100ns: acct_info.total_user_time as u64,
                total_kernel_time_100ns: acct_info.total_kernel_time as u64,
                read_operations: acct_info.read_operation_count,
                write_operations: acct_info.write_operation_count,
                read_bytes: acct_info.read_transfer_count,
                write_bytes: acct_info.write_transfer_count,
                peak_process_memory,
                peak_job_memory,
            })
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
            let pids: Vec<u32> =
                list.process_id_list[..count].iter().map(|&pid| pid as u32).collect();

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

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The limit flags the job was created with, read back from the
        /// kernel.
        fn limit_flags(job: &JobObjectContainer) -> u32 {
            // SAFETY: a plain-data C struct, for which all zeroes is valid.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned = 0u32;
            // SAFETY: `info` is a writable buffer of the size passed, and the
            // job handle is valid for `job`'s lifetime.
            let ok = unsafe {
                QueryInformationJobObject(
                    job.handle(),
                    JobObjectExtendedLimitInformation,
                    &mut info as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    &mut returned,
                )
            };
            assert_ne!(
                ok,
                0,
                "QueryInformationJobObject: {}",
                std::io::Error::last_os_error()
            );
            info.BasicLimitInformation.LimitFlags
        }

        /// `die_on_unhandled_exception` sets the kernel limit, next to the
        /// `KILL_ON_JOB_CLOSE` every container has, and only when asked.
        #[test]
        fn die_on_unhandled_exception_is_set_only_when_requested() {
            let plain = JobObjectContainer::create("plain", &JobObjectConfig::default())
                .expect("create a job");
            let flags = limit_flags(&plain);
            assert_ne!(flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
            assert_eq!(flags & JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, 0);

            let config = JobObjectConfig {
                die_on_unhandled_exception: true,
                ..JobObjectConfig::default()
            };
            let dying = JobObjectContainer::create("dying", &config).expect("create a job");
            let flags = limit_flags(&dying);
            assert_ne!(flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
            assert_ne!(flags & JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, 0);
        }
    }
}

#[cfg(windows)]
pub use windows_impl::*;

// Stub for non-Windows platforms
#[cfg(not(windows))]
pub struct JobObjectContainer;

#[cfg(not(windows))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuRateLimit {
    HardCap(u32),
    Weight(u32),
}

#[cfg(not(windows))]
#[derive(Debug, Clone, Default)]
pub struct JobMetrics {
    pub active_processes: u32,
    pub total_processes: u32,
    pub total_user_time_100ns: u64,
    pub total_kernel_time_100ns: u64,
    pub read_operations: u64,
    pub write_operations: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub peak_process_memory: usize,
    pub peak_job_memory: usize,
}

#[cfg(not(windows))]
#[derive(Debug, Clone, Default)]
pub struct JobObjectConfig {
    pub active_process_limit: u32,
    pub process_memory_limit: usize,
    pub cpu_rate: Option<CpuRateLimit>,
    pub die_on_unhandled_exception: bool,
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

    pub fn query_metrics(&self) -> Result<JobMetrics, ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }
}

#[cfg(not(windows))]
impl ah_proc_contain::ContainedProcess for JobObjectContainer {
    fn id(&self) -> ah_proc_contain::ContainerId {
        ah_proc_contain::ContainerId::new("stub")
    }

    fn list_pids(&self) -> Result<Vec<u32>, ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }

    fn freeze(&self) -> Result<(), ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }

    fn thaw(&self) -> Result<(), ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }

    fn kill(&self) -> Result<(), ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }

    fn wait_empty(
        &self,
        _timeout: std::time::Duration,
    ) -> Result<bool, ah_proc_contain::ContainError> {
        Err(ah_proc_contain::ContainError::not_supported(
            "Job Objects are only available on Windows",
        ))
    }
}
