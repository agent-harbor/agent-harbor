// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-owner Windows command containment and confirmed retirement.
//!
//! Keeps Rust's `Command` argument, environment, and stdio handling. The child
//! starts suspended, is assigned to a private non-inherited Job, and only then
//! resumes. Unlike a PID tree sweep, termination addresses the retained Job;
//! completion requires exact process-object waits and a final empty Job query.
//! This is not crash-atomic allocation: owner death between suspended creation
//! and Job assignment can orphan the suspended child. The separate
//! [`WindowsAtomicCommand`] API uses a creation-time Job list; legacy `Command`
//! callers do not acquire that guarantee until explicitly migrated.

use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, ERROR_NOT_FOUND, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetExitCodeProcess, GetProcessId, GetProcessIdOfThread,
    OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
};

mod atomic_launch;
mod session_classifier;
pub use atomic_launch::{
    WindowsAtomicCommand, WindowsAtomicProcess, WindowsEnvironment, WindowsStdio,
    native_command_line_length,
};
use session_classifier::SessionClassifier;
pub use session_classifier::SessionPreparationReservation;
pub use session_classifier::{
    PrivateServiceScopeAccess, PrivateWorkloadScope, current_execution_domain,
    current_private_service_scope, current_process_is_session_member,
    process_is_private_workload_member,
};

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: every caller transfers one newly returned, valid Win32 handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Optional resource limits installed on the private Job before the suspended
/// root executes its first instruction, so no descendant can run unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowsJobLimits {
    /// `JOB_OBJECT_LIMIT_JOB_MEMORY`: the committed memory of every process in
    /// the Job combined. An allocation that would exceed it fails. See
    /// <https://learn.microsoft.com/windows/win32/api/winnt/ns-winnt-jobobject_extended_limit_information>.
    pub job_memory_bytes: Option<usize>,
}

/// A retained, cloneable retirement capability. Dropping the last capability
/// closes the kill-on-close Job as a fail-safe, but is not completion evidence.
#[derive(Clone, Debug)]
pub struct WindowsCommandJob(Arc<Mutex<JobState>>, Arc<TerminationCapability>);

/// Request-only authority, independent of the confirmation mutex. Drop must
/// still be able to terminate an exact owner when a waiter holds/poisons that
/// mutex; a request is deliberately not a physical-retirement receipt.
#[derive(Debug)]
struct TerminationCapability {
    job: Arc<OwnedHandle>,
    root: Arc<OwnedHandle>,
    assigned: std::sync::atomic::AtomicBool,
}

#[derive(Debug)]
struct JobState {
    job: Arc<OwnedHandle>,
    // Query handles to this separate child Job cannot pin the anonymous
    // kill-on-close ancestor. Generic terminal Jobs deliberately have none.
    classifier: Option<SessionClassifier>,
    root: Arc<OwnedHandle>,
    members: BTreeMap<u32, OwnedHandle>,
    termination_requested: bool,
    assigned: bool,
    retired: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartStep {
    Assign,
    Classifier,
    Resume,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetireStep {
    Capture,
    Terminate,
    Wait,
    Confirm,
}

/// Spawn failure retaining any allocated process/Job. Callers must retain this
/// error until `retire` succeeds; reporting the error is not cleanup evidence.
#[derive(Debug)]
pub struct WindowsCommandSpawnError {
    cause: io::Error,
    pending: Option<WindowsCommandJob>,
}

impl std::fmt::Display for WindowsCommandSpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self
            .pending
            .as_ref()
            // Reporting a bounded retirement failure must itself be bounded.
            // A busy/poisoned confirmation lock is uncertainty, not retirement.
            .is_some_and(|job| {
                job.0
                    .try_lock()
                    .map(|state| {
                        !state.retired
                            || state
                                .classifier
                                .as_ref()
                                .is_some_and(|classifier| !classifier.retirement_confirmed())
                    })
                    .unwrap_or(true)
            });
        write!(
            f,
            "contained command startup failed: {} (cleanup pending: {pending})",
            self.cause
        )
    }
}
impl std::error::Error for WindowsCommandSpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}
impl From<io::Error> for WindowsCommandSpawnError {
    fn from(cause: io::Error) -> Self {
        Self {
            cause,
            pending: None,
        }
    }
}
impl WindowsCommandSpawnError {
    /// Best-effort request through retained handles, without waiting for a
    /// confirmation lock. The error continues to own the retry capability.
    pub fn request_termination(&self) -> io::Result<()> {
        match &self.pending {
            Some(job) => job.request_termination(),
            None => Ok(()),
        }
    }
    /// Retry cleanup through the original handles, including assignment/resume
    /// failures. No capability is discarded when this returns an error.
    pub fn retire(&self, timeout: Duration) -> io::Result<()> {
        match &self.pending {
            Some(job) => job.terminate_and_wait(timeout),
            None => Ok(()),
        }
    }
}

/// Child stdio plus an independently retained process/Job capability.
pub struct WindowsCommandProcess {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    pub control: WindowsCommandJob,
    pid: u32,
}

impl WindowsCommandProcess {
    /// Diagnostic PID; never used as a termination capability.
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// Observe the exact root without allocating a blocking waiter or reaping
    /// away the retirement capability. Descendants may still occupy the Job.
    /// Wait on the process object first: a terminated program can return 259,
    /// the same numeric value as STILL_ACTIVE. Exit-code polling alone cannot
    /// distinguish those states. See Microsoft's GetExitCodeProcess contract:
    /// <https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess>.
    pub fn try_wait(&self) -> io::Result<Option<std::process::ExitStatus>> {
        use std::os::windows::process::ExitStatusExt;
        let state = self
            .control
            .0
            .lock()
            .map_err(|_| io::Error::other("command Job lock poisoned"))?;
        match unsafe { WaitForSingleObject(state.root.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(state.root.as_raw_handle(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(std::process::ExitStatus::from_raw(code)))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// A duplicate of the exact root process handle, for asynchronous exit
    /// observation (for example `RegisterWaitForSingleObject`) without parking
    /// a thread in [`Self::wait`]. Holding it keeps the process *object* (and
    /// so its PID) from being recycled; it confers no retirement authority,
    /// which stays with [`Self::control`].
    pub fn root_handle(&self) -> io::Result<OwnedHandle> {
        self.control
            .0
            .lock()
            .map_err(|_| io::Error::other("command Job lock poisoned"))?
            .root
            .try_clone()
    }

    /// Wait on the owned root object without holding the retirement mutex, so
    /// another thread can terminate a quiet command while its waiter is idle.
    pub fn wait(&self) -> io::Result<std::process::ExitStatus> {
        use std::os::windows::process::ExitStatusExt;
        let root = self
            .control
            .0
            .lock()
            .map_err(|_| io::Error::other("command Job lock poisoned"))?
            .root
            .try_clone()?;
        if unsafe { WaitForSingleObject(root.as_raw_handle(), u32::MAX) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut code = 0;
        if unsafe { GetExitCodeProcess(root.as_raw_handle(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(std::process::ExitStatus::from_raw(code))
    }
}

impl WindowsCommandJob {
    /// Query this exact retained anonymous Job using an already-open process
    /// object. Launcher exit does not end descendant ownership. This grants no
    /// handle export, PID lookup, signalling, or liveness/retirement inference;
    /// native query failures remain errors, never negative membership evidence.
    pub fn contains_process(&self, process: &OwnedHandle) -> io::Result<bool> {
        let mut member = 0;
        if unsafe {
            IsProcessInJob(
                process.as_raw_handle(),
                self.1.job.as_raw_handle(),
                &mut member,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(member != 0)
    }

    /// Spawn a command into a private Job before allowing its first instruction.
    /// The result owns configured stdio and the exact process handle transferred
    /// from Rust's Child. Post-allocation errors retain those cleanup capabilities.
    ///
    /// `Command` is consumed so its temporary suspended creation flags cannot
    /// accidentally be reused by a caller for an uncontained spawn.
    /// This launcher replaces caller-specified Windows creation flags with
    /// `CREATE_SUSPENDED | CREATE_NO_WINDOW`; it is for headless commands only.
    pub fn spawn(command: Command) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        Self::spawn_with(command, |_| Ok(()))
    }

    /// [`Self::spawn`] with `limits` applied to the private Job before the root
    /// is resumed. The kill-on-close and ownership guarantees are unchanged.
    pub fn spawn_with_limits(
        command: Command,
        limits: WindowsJobLimits,
    ) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        Self::spawn_limited_with(command, None, limits, |_| Ok(()))
    }

    /// Spawn an AH session, publishing a query-only classifier before allocation.
    /// The authoritative kill-on-close ancestor stays anonymous and private;
    /// holding a classifier handle cannot defeat its crash cleanup. Ordinary
    /// recorded commands must continue to use [`Self::spawn`].
    pub fn spawn_session(
        command: Command,
    ) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        Self::spawn_classified_with(command, Some(SessionClassifier::publish()?), |_| Ok(()))
    }

    /// Start a workload that explicitly owns private service roots. Its services
    /// remain inside this anonymous owner Job; this grants no escaped spawn.
    /// The caller must retain/retire the returned owner through root completion.
    /// Descendants can warm-use these private services, but cold-start requires
    /// the retained live root witness in the caller's immediate Job.
    pub fn spawn_private_workload(
        command: Command,
        scope: PrivateWorkloadScope,
    ) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        Self::spawn_classified_with(
            command,
            Some(SessionClassifier::publish_private(scope)?),
            |_| Ok(()),
        )
    }

    fn spawn_with(
        command: Command,
        before: impl FnMut(StartStep) -> io::Result<()>,
    ) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        Self::spawn_classified_with(command, None, before)
    }

    fn spawn_classified_with(
        command: Command,
        classifier: Option<SessionClassifier>,
        before: impl FnMut(StartStep) -> io::Result<()>,
    ) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        Self::spawn_limited_with(command, classifier, WindowsJobLimits::default(), before)
    }

    fn spawn_limited_with(
        mut command: Command,
        mut classifier: Option<SessionClassifier>,
        job_limits: WindowsJobLimits,
        mut before: impl FnMut(StartStep) -> io::Result<()>,
    ) -> Result<WindowsCommandProcess, WindowsCommandSpawnError> {
        // No name or inheritable SECURITY_ATTRIBUTES: untrusted descendants
        // cannot acquire this Job's administrative handle through inheritance.
        let job = Arc::new(owned(unsafe {
            CreateJobObjectW(std::ptr::null(), std::ptr::null())
        })?);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(bytes) = job_limits.job_memory_bytes {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            limits.JobMemoryLimit = bytes;
        }
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        command.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        let mut child = command.spawn()?;
        if let Some(classifier) = classifier.as_mut() {
            classifier.execution_allocated();
        }
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let pid = child.id();
        // Infallible ownership transfer (stable since Rust 1.63): there is no
        // duplicate-handle failure window with an unowned suspended child.
        let root = Arc::new(OwnedHandle::from(child));
        let termination = Arc::new(TerminationCapability {
            job: job.clone(),
            root: root.clone(),
            assigned: std::sync::atomic::AtomicBool::new(false),
        });
        let control = Self(
            Arc::new(Mutex::new(JobState {
                job,
                classifier,
                root,
                members: BTreeMap::new(),
                termination_requested: false,
                assigned: false,
                retired: false,
            })),
            termination,
        );
        let mut initialize = || -> io::Result<()> {
            let mut state =
                control.0.lock().map_err(|_| io::Error::other("command Job lock poisoned"))?;
            before(StartStep::Assign)?;
            if unsafe {
                AssignProcessToJobObject(state.job.as_raw_handle(), state.root.as_raw_handle())
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            state.assigned = true;
            control.1.assigned.store(true, std::sync::atomic::Ordering::Release);
            let JobState {
                classifier, root, ..
            } = &mut *state;
            if let Some(classifier) = classifier.as_mut() {
                before(StartStep::Classifier)?;
                classifier.assign(root)?;
            }
            before(StartStep::Resume)?;
            resume_initial_thread(&state.root, pid)
        };
        if let Err(cause) = initialize() {
            return Err(WindowsCommandSpawnError {
                cause,
                pending: Some(control),
            });
        }
        Ok(WindowsCommandProcess {
            stdin,
            stdout,
            stderr,
            control,
            pid,
        })
    }

    /// Stop the whole owned command tree and prove physical retirement. Errors
    /// and timeouts retain the exact handles and current phase for another call.
    /// Success is idempotent, including after normal root exit.
    ///
    /// Windows termination is asynchronous; an empty Job list alone is not an
    /// exact-object wait. See the remarks for TerminateJobObject:
    /// <https://learn.microsoft.com/windows/win32/api/jobapi2/nf-jobapi2-terminatejobobject>.
    pub fn terminate_and_wait(&self, timeout: Duration) -> io::Result<()> {
        self.terminate_and_wait_with(timeout, |_| Ok(()))
    }

    /// Request termination without capturing inventory or acquiring the
    /// confirmation mutex. Safe in Drop and while a reader owns other clones.
    /// Always retain this capability for a later `terminate_and_wait` receipt;
    /// success here means only that Windows accepted the termination request.
    pub fn request_termination(&self) -> io::Result<()> {
        let job_error = if unsafe { TerminateJobObject(self.1.job.as_raw_handle(), 1) } == 0 {
            let error = io::Error::last_os_error();
            Some(io::Error::new(
                error.kind(),
                format!("request TerminateJobObject: {error}"),
            ))
        } else {
            None
        };
        // A successfully assigned root is already covered by the accepted Job
        // request. A second TerminateProcess may race asynchronous termination
        // and return ACCESS_DENIED while the process is not yet signalled.
        // Never turn that denial into proof or require a redundant root kill.
        // https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess
        if self.1.assigned.load(std::sync::atomic::Ordering::Acquire) {
            return match job_error {
                Some(error) => Err(error),
                None => Ok(()),
            };
        }
        // Assignment may have failed before the suspended root entered the Job.
        // Address that retained process directly, never a re-opened numeric PID.
        let root_error = match unsafe { WaitForSingleObject(self.1.root.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => None,
            WAIT_TIMEOUT => {
                if unsafe { TerminateProcess(self.1.root.as_raw_handle(), 1) } == 0 {
                    let error = io::Error::last_os_error();
                    if unsafe { WaitForSingleObject(self.1.root.as_raw_handle(), 0) }
                        != WAIT_OBJECT_0
                    {
                        Some(io::Error::new(
                            error.kind(),
                            format!("request TerminateProcess for retained root: {error}"),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => Some(io::Error::last_os_error()),
        };
        match job_error.or(root_error) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn terminate_and_wait_with(
        &self,
        timeout: Duration,
        mut before: impl FnMut(RetireStep) -> io::Result<()>,
    ) -> io::Result<()> {
        let deadline = Instant::now().checked_add(timeout).unwrap_or_else(Instant::now);
        let mut state = loop {
            match self.0.try_lock() {
                Ok(state) => break state,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err(io::Error::other("command Job lock poisoned"));
                }
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1))
                }
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "command Job retirement busy",
                    ));
                }
            }
        };
        if state.retired {
            return state.retire_classifier();
        }
        before(RetireStep::Capture)?;
        if state.assigned {
            state.capture_members(deadline)?;
        }
        if !state.termination_requested {
            before(RetireStep::Terminate)?;
            let stopped = if !state.assigned
                && unsafe { WaitForSingleObject(state.root.as_raw_handle(), 0) } == WAIT_OBJECT_0
            {
                // External termination may win an assignment-failure race.
                // Exact-object absence, not TerminateProcess success, is proof.
                1
            } else if state.assigned {
                unsafe { TerminateJobObject(state.job.as_raw_handle(), 1) }
            } else {
                unsafe { TerminateProcess(state.root.as_raw_handle(), 1) }
            };
            if stopped == 0 {
                return Err(io::Error::last_os_error());
            }
            state.termination_requested = true;
        }
        loop {
            before(RetireStep::Wait)?;
            wait_until(&state.root, deadline)?;
            if !state.assigned {
                state.retired = true;
                return state.retire_classifier();
            }
            state.capture_members(deadline)?;
            for member in state.members.values() {
                wait_until(member, deadline)?;
            }
            before(RetireStep::Confirm)?;
            if state.capture_members(deadline)?.is_empty() {
                state.retired = true;
                return state.retire_classifier();
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "command Job remains populated",
                ));
            }
        }
    }
}

impl JobState {
    fn retire_classifier(&mut self) -> io::Result<()> {
        if let Some(classifier) = self.classifier.as_mut() {
            classifier.confirm_retirement()?;
        }
        Ok(())
    }

    fn capture_members(&mut self, deadline: Instant) -> io::Result<Vec<u32>> {
        let ids = query_members(self.job.as_raw_handle(), deadline)?;
        for &pid in &ids {
            if Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Job member capture timed out",
                ));
            }
            if let Some(previous) = self.members.get(&pid) {
                match unsafe { WaitForSingleObject(previous.as_raw_handle(), 0) } {
                    WAIT_TIMEOUT => continue,
                    WAIT_OBJECT_0 => { /* A recycled PID must be opened/validated anew. */ }
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            let handle = unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(code) if code == ERROR_INVALID_PARAMETER as i32 || code == ERROR_NOT_FOUND as i32)
                {
                    continue; // The query raced a normal exit.
                }
                return Err(error);
            }
            let handle = owned(handle)?;
            let mut member = 0;
            if unsafe {
                IsProcessInJob(
                    handle.as_raw_handle(),
                    self.job.as_raw_handle(),
                    &mut member,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            // OpenProcess may race PID reuse: membership, not the PID, binds
            // this retained process object to our private Job.
            if member != 0 {
                self.members.insert(pid, handle);
            }
        }
        Ok(ids)
    }
}

fn wait_until(process: &OwnedHandle, deadline: Instant) -> io::Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let millis = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    match unsafe { WaitForSingleObject(process.as_raw_handle(), millis) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "command process has not retired",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

fn query_members(job: HANDLE, deadline: Instant) -> io::Result<Vec<u32>> {
    // The Win32 flexible-array declaration includes ProcessIdList[1]. Counting
    // that embedded slot as header space makes the kernel's buffer capacity one
    // larger than ours, falsely rejecting valid lists at each growth boundary.
    // https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_process_id_list
    let header = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
    let mut capacity = 8usize;
    loop {
        let bytes = header
            .checked_add(
                capacity
                    .checked_mul(std::mem::size_of::<usize>())
                    .ok_or_else(|| io::Error::other("Job list capacity overflow"))?,
            )
            .ok_or_else(|| io::Error::other("Job list size overflow"))?;
        let len = u32::try_from(bytes).map_err(|_| io::Error::other("Job list too large"))?;
        let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
        let result = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                storage.as_mut_ptr().cast(),
                len,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: usize alignment and allocation cover the complete header.
        let list = unsafe { &*storage.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let count = list.NumberOfProcessIdsInList as usize;
        if result == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_MORE_DATA as i32)
        {
            return Err(io::Error::last_os_error());
        }
        if result == 0 || list.NumberOfAssignedProcesses as usize > count {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Job member query timed out",
                ));
            }
            capacity = capacity
                .checked_mul(2)
                .ok_or_else(|| io::Error::other("Job list growth overflow"))?;
            continue;
        }
        if count > capacity {
            return Err(io::Error::other("invalid Job list length"));
        }
        // SAFETY: successful query initialized count elements within storage.
        return unsafe { std::slice::from_raw_parts(list.ProcessIdList.as_ptr(), count) }
            .iter()
            .map(|pid| u32::try_from(*pid).map_err(|_| io::Error::other("invalid Job PID")))
            .collect();
    }
}

/// Rust's stable Child API does not retain CreateProcessW's initial-thread
/// handle. Discover that one thread while the exact root is STILL suspended,
/// retain/validate its handle, and resume it only after Job assignment.
/// <https://learn.microsoft.com/windows/win32/toolhelp/traversing-the-thread-list>
fn resume_initial_thread(root: &OwnedHandle, pid: u32) -> io::Result<()> {
    resume_initial_thread_with(root, pid, |_| Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadStep {
    Snapshot,
    Open,
    Resume,
}

fn retain_unique_thread(found: &mut Option<OwnedHandle>, thread: OwnedHandle) -> io::Result<()> {
    if found.is_some() {
        return Err(io::Error::other(
            "suspended command has ambiguous initial thread",
        ));
    }
    *found = Some(thread);
    Ok(())
}

fn resume_initial_thread_with(
    root: &OwnedHandle,
    pid: u32,
    mut before: impl FnMut(ThreadStep) -> io::Result<()>,
) -> io::Result<()> {
    if unsafe { GetProcessId(root.as_raw_handle()) } != pid
        || unsafe { WaitForSingleObject(root.as_raw_handle(), 0) } != WAIT_TIMEOUT
    {
        return Err(io::Error::other(
            "suspended command root identity is not live",
        ));
    }
    before(ThreadStep::Snapshot)?;
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of_val(&entry) as u32;
    let mut found = None;
    let mut next = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while next != 0 {
        if entry.th32OwnerProcessID == pid {
            before(ThreadStep::Open)?;
            let thread = owned(unsafe {
                OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
                    0,
                    entry.th32ThreadID,
                )
            })?;
            if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != pid
                || unsafe { WaitForSingleObject(root.as_raw_handle(), 0) } != WAIT_TIMEOUT
            {
                return Err(io::Error::other("suspended command identity changed"));
            }
            retain_unique_thread(&mut found, thread)?;
        }
        next = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    if io::Error::last_os_error().raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(io::Error::last_os_error());
    }
    let thread =
        found.ok_or_else(|| io::Error::other("suspended command initial thread missing"))?;
    before(ThreadStep::Resume)?;
    if unsafe { WaitForSingleObject(root.as_raw_handle(), 0) } != WAIT_TIMEOUT {
        return Err(io::Error::other("suspended command exited before resume"));
    }
    if unsafe { ResumeThread(thread.as_raw_handle()) } != 1 {
        return Err(io::Error::other(
            "command initial thread was not suspended exactly once",
        ));
    }
    Ok(())
}

#[cfg(test)]
fn write_test_diagnostic(
    primary: &mut impl io::Write,
    fallback: &mut impl io::Write,
    message: std::fmt::Arguments<'_>,
) -> io::Result<()> {
    match writeln!(primary, "{message}").and_then(|()| primary.flush()) {
        Ok(()) => Ok(()),
        Err(primary_error) => {
            writeln!(fallback, "test diagnostic stderr failed ({primary_error}); {message}")
                .and_then(|()| fallback.flush())
                .map_err(|fallback_error| io::Error::new(fallback_error.kind(), format!(
                    "test diagnostic stderr failed ({primary_error}); stdout fallback failed ({fallback_error})"
                )))
        }
    }
}

#[cfg(test)]
fn report_test_diagnostic(message: std::fmt::Arguments<'_>) {
    // Logging-Guidelines.md permits test failure diagnostics. Drop must not
    // panic again on a broken console: try stdout after stderr and explicitly
    // accept best-effort delivery if both fail. Existing unique evidence files
    // remain the durable record; no global logger or new log subsystem is used.
    let _ = write_test_diagnostic(&mut io::stderr(), &mut io::stdout(), message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::Stdio;
    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
        succeeded: bool,
    }
    impl TestLog {
        fn new(name: &str) -> TestResult<Self> {
            let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-proc-contain");
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
            ));
            Ok(Self {
                file: std::fs::File::create(&path)?,
                path,
                succeeded: false,
            })
        }
    }
    impl Drop for TestLog {
        fn drop(&mut self) {
            if let Err(error) = self.file.flush() {
                report_test_diagnostic(format_args!(
                    "Cannot flush {}: {error}",
                    self.path.display()
                ));
            }
            if !self.succeeded || std::thread::panicking() {
                report_test_diagnostic(format_args!(
                    "Windows containment log: {} ({} bytes)",
                    self.path.display(),
                    self.file.metadata().map(|m| m.len()).unwrap_or(0)
                ));
            }
        }
    }

    struct OwnedWorkload(WindowsCommandProcess);
    impl Drop for OwnedWorkload {
        fn drop(&mut self) {
            if let Err(error) = self.0.control.terminate_and_wait(Duration::from_secs(10)) {
                report_test_diagnostic(format_args!(
                    "Owned containment fixture cleanup failed: {error}"
                ));
            }
        }
    }
    struct FailedWorkload(WindowsCommandSpawnError);
    impl Drop for FailedWorkload {
        fn drop(&mut self) {
            if let Err(error) = self.0.retire(Duration::from_secs(10)) {
                report_test_diagnostic(format_args!(
                    "Owned failed-start fixture cleanup failed: {error}"
                ));
            }
        }
    }

    #[test]
    fn test_windows_test_diagnostics_preserve_output_and_handle_broken_streams() -> TestResult {
        let mut log = TestLog::new("test-diagnostic-output")?;
        let message = "Windows containment log: C:\\test path\\evidence.log (37 bytes)";
        let mut primary = Vec::new();
        let mut fallback = Vec::new();
        write_test_diagnostic(&mut primary, &mut fallback, format_args!("{message}"))?;
        writeln!(
            log.file,
            "normal primary={primary:?}; fallback={fallback:?}"
        )?;
        assert_eq!(primary, format!("{message}\n").as_bytes());
        assert!(fallback.is_empty());

        struct FaultWriter {
            bytes: Vec<u8>,
            limit: usize,
            fail_flush: bool,
        }
        impl Write for FaultWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let count = bytes.len().min(self.limit.saturating_sub(self.bytes.len()));
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "deliberate write failure",
                    ));
                }
                self.bytes.extend_from_slice(&bytes[..count]);
                Ok(count)
            }
            fn flush(&mut self) -> io::Result<()> {
                if self.fail_flush {
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "deliberate flush failure",
                    ))
                } else {
                    Ok(())
                }
            }
        }
        for (limit, fail_flush, reason) in [
            (0, false, "deliberate write failure"),
            (7, false, "deliberate write failure"),
            (usize::MAX, true, "deliberate flush failure"),
        ] {
            let mut primary = FaultWriter {
                bytes: Vec::new(),
                limit,
                fail_flush,
            };
            let mut fallback = Vec::new();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                write_test_diagnostic(&mut primary, &mut fallback, format_args!("{message}"))
            }));
            writeln!(
                log.file,
                "limit={limit}; flush={fail_flush}; result={result:?}; primary={:?}; fallback={fallback:?}",
                primary.bytes
            )?;
            assert!(matches!(result, Ok(Ok(()))));
            assert_eq!(
                fallback,
                format!("test diagnostic stderr failed ({reason}); {message}\n").as_bytes()
            );
        }
        let mut primary = FaultWriter {
            bytes: Vec::new(),
            limit: 0,
            fail_flush: false,
        };
        let mut fallback = FaultWriter {
            bytes: Vec::new(),
            limit: usize::MAX,
            fail_flush: true,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            write_test_diagnostic(&mut primary, &mut fallback, format_args!("{message}"))
        }));
        writeln!(
            log.file,
            "both streams fail: {result:?}; fallback={:?}",
            fallback.bytes
        )?;
        let error = match result {
            Ok(Err(error)) => error,
            other => {
                return Err(format!("expected nonpanicking output error, got {other:?}").into());
            }
        };
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(error.to_string().contains("stderr failed (deliberate write failure)"));
        assert!(error.to_string().contains("stdout fallback failed (deliberate flush failure)"));
        assert_eq!(
            fallback.bytes,
            format!("test diagnostic stderr failed (deliberate write failure); {message}\n")
                .as_bytes()
        );
        log.succeeded = true;
        Ok(())
    }

    fn state_lock(job: &WindowsCommandJob) -> io::Result<std::sync::MutexGuard<'_, JobState>> {
        job.0.lock().map_err(|_| io::Error::other("test Job lock poisoned"))
    }

    fn workload() -> Command {
        let mut command = Command::new("cmd.exe");
        command
            .args(["/d", "/c", "echo ready & ping -t 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn wait_for_descendant(child: &WindowsCommandProcess) -> TestResult<Vec<u32>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = state_lock(&child.control)?;
            let ids = query_members(state.job.as_raw_handle(), deadline)?;
            if ids.len() >= 2 {
                return Ok(ids);
            }
            assert!(
                Instant::now() < deadline,
                "real command did not spawn descendant"
            );
            drop(state);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The flexible-array struct already contains one PID slot. Exercise the
    /// first and second growth boundaries with exact suspended process handles.
    /// This isolates the query contract, not crash-atomic process allocation:
    /// no fixture process is resumed or allowed to create console descendants.
    #[test]
    fn test_windows_job_query_exact_growth_boundaries() -> TestResult {
        struct ExactChild(std::process::Child);
        impl Drop for ExactChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut log = TestLog::new("job-query-growth-suspended")?;
        writeln!(
            log.file,
            "starting query-only fixture; pid={}",
            std::process::id()
        )?;
        log.file.flush()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> TestResult {
            let mut failures = Vec::new();
            for count in [9usize, 17] {
                let job = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
                    unsafe { std::mem::zeroed() };
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if unsafe {
                    SetInformationJobObject(
                        job.as_raw_handle(),
                        JobObjectExtendedLimitInformation,
                        (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        std::mem::size_of_val(&limits) as u32,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error().into());
                }
                // Each Child owns its exact creation handle immediately. Even
                // a failed assignment is cleaned up without querying this Job.
                let mut children = Vec::new();
                let mut expected = Vec::new();
                for _ in 0..count {
                    let child = ExactChild(
                        Command::new(std::env::current_exe()?)
                            .creation_flags(
                                CREATE_SUSPENDED
                                    | windows_sys::Win32::System::Threading::DETACHED_PROCESS,
                            )
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()?,
                    );
                    if unsafe {
                        AssignProcessToJobObject(job.as_raw_handle(), child.0.as_raw_handle())
                    } == 0
                    {
                        return Err(io::Error::last_os_error().into());
                    }
                    assert_eq!(
                        unsafe { WaitForSingleObject(child.0.as_raw_handle(), 0) },
                        WAIT_TIMEOUT
                    );
                    expected.push(child.0.id());
                    children.push(child);
                }
                let observed = query_members(
                    job.as_raw_handle(),
                    Instant::now() + Duration::from_secs(10),
                );
                writeln!(
                    log.file,
                    "count={count}; exact_created={expected:?}; query={observed:?}"
                )?;
                log.file.flush()?;
                // Retire via the exact Job and join every exact Child BEFORE
                // asserting the query, so its intended RED cannot impede cleanup.
                if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
                    return Err(io::Error::last_os_error().into());
                }
                for child in &mut children {
                    assert_eq!(
                        unsafe { WaitForSingleObject(child.0.as_raw_handle(), 10_000) },
                        WAIT_OBJECT_0
                    );
                    assert_eq!(child.0.wait()?.code(), Some(1));
                }
                writeln!(
                    log.file,
                    "count={count}; all_exact_creation_handles_retired=true"
                )?;
                match observed {
                    Ok(observed) => assert_eq!(
                        observed.into_iter().collect::<std::collections::BTreeSet<_>>(),
                        expected.into_iter().collect::<std::collections::BTreeSet<_>>()
                    ),
                    Err(error) => failures.push(format!("count={count}: {error}")),
                }
            }
            assert!(failures.is_empty(), "query failures: {failures:?}");
            Ok(())
        }));
        match result {
            Ok(Ok(())) => {
                log.succeeded = true;
                Ok(())
            }
            Ok(Err(error)) => {
                writeln!(log.file, "FAILED: {error:#}")?;
                Err(error)
            }
            Err(panic) => {
                let message = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic");
                let _ = writeln!(log.file, "PANIC: {message}");
                std::panic::resume_unwind(panic)
            }
        }
    }

    #[test]
    fn test_windows_command_job_try_wait_preserves_exit_codes() -> TestResult {
        let mut log = TestLog::new("job-try-wait-exit-codes")?;
        for code in [0, 17, 259] {
            writeln!(log.file, "exit_code={code} phase=before-spawn")?;
            let mut command = Command::new("cmd.exe");
            command
                .args(["/d", "/c", &format!("set /p gate= & exit /b {code}")])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = match WindowsCommandJob::spawn(command) {
                Ok(child) => OwnedWorkload(child),
                Err(error) => {
                    let failed = FailedWorkload(error);
                    writeln!(log.file, "spawn failed: {}", failed.0)?;
                    return Err(io::Error::other(failed.0.to_string()).into());
                }
            };
            // The private stdin gate keeps the exact owned root live until the
            // observation has been recorded; cleanup is owned before assertions.
            let live = child.0.try_wait()?;
            writeln!(log.file, "exit_code={code} live_poll={live:?}")?;
            assert!(live.is_none());
            let mut stdin =
                child.0.stdin.take().ok_or_else(|| io::Error::other("missing stdin"))?;
            stdin.write_all(b"continue\r\n")?;
            drop(stdin);
            let deadline = Instant::now() + Duration::from_secs(5);
            let status = loop {
                if let Some(status) = child.0.try_wait()? {
                    break status;
                }
                assert!(Instant::now() < deadline, "gated owned root did not exit");
                std::thread::sleep(Duration::from_millis(5));
            };
            writeln!(log.file, "exit_code={code} exited={status:?}")?;
            // STILL_ACTIVE's numeric value is a legitimate final exit code.
            // Only the exact process object's signalled state distinguishes it.
            assert_eq!(status.code(), Some(code));
            assert_eq!(child.0.try_wait()?.map(|s| s.code()), Some(Some(code)));
            child.0.control.terminate_and_wait(Duration::from_secs(5))?;
            assert_eq!(child.0.wait()?.code(), Some(code));
            assert_eq!(child.0.try_wait()?.map(|s| s.code()), Some(Some(code)));
        }
        log.succeeded = true;
        Ok(())
    }

    #[test]
    fn test_windows_command_job_retires_root_descendant_and_retries_proof() -> TestResult {
        let mut log = TestLog::new("job-retirement")?;
        for failed_step in [
            RetireStep::Capture,
            RetireStep::Terminate,
            RetireStep::Wait,
            RetireStep::Confirm,
        ] {
            let mut child = OwnedWorkload(WindowsCommandJob::spawn(workload())?);
            let pids = wait_for_descendant(&child.0)?;
            writeln!(log.file, "failure={failed_step:?} owned={pids:?}")?;
            let failed = child.0.control.terminate_and_wait_with(Duration::from_secs(10), |step| {
                if step == failed_step {
                    Err(io::Error::other("injected retirement operation failure"))
                } else {
                    Ok(())
                }
            });
            assert!(failed.is_err());
            child.0.control.terminate_and_wait(Duration::from_secs(10))?;
            child.0.wait()?;
            let state = state_lock(&child.0.control)?;
            assert!(
                query_members(
                    state.job.as_raw_handle(),
                    Instant::now() + Duration::from_secs(1)
                )?
                .is_empty()
            );
            assert!(state.members.len() >= 2);
            for handle in state.members.values() {
                assert_eq!(
                    unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
                    WAIT_OBJECT_0
                );
            }
            drop(state);
            // EOF is checked only AFTER exact-object waits and empty Job proof.
            let mut output = String::new();
            let mut stdout =
                child.0.stdout.take().ok_or_else(|| io::Error::other("missing piped stdout"))?;
            std::io::Read::read_to_string(&mut stdout, &mut output)?;
            writeln!(log.file, "retired; stdout={output:?}")?;
            child.0.control.terminate_and_wait(Duration::from_secs(1))?;
        }
        log.succeeded = true;
        Ok(())
    }

    #[test]
    fn test_windows_command_spawn_error_reporting_is_bounded_while_retirement_busy() -> TestResult {
        let mut log = TestLog::new("spawn-error-busy-report")?;
        let failed = match WindowsCommandJob::spawn_with(workload(), |step| {
            if step == StartStep::Resume {
                Err(io::Error::other("original startup failure"))
            } else {
                Ok(())
            }
        }) {
            Err(error) => Arc::new(FailedWorkload(error)),
            Ok(child) => {
                let _cleanup = OwnedWorkload(child);
                return Err("startup failure injection unexpectedly succeeded".into());
            }
        };
        let job = failed.0.pending.as_ref().ok_or("startup owner lost")?;
        let held = state_lock(job)?;
        let reporting = failed.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let failure = reporting.0.retire(Duration::from_millis(20));
            let _ = ready_tx.send(());
            let diagnostic = format!("{}", reporting.0);
            let _ = tx.send((failure, diagnostic));
        });
        let ready = ready_rx.recv_timeout(Duration::from_secs(2));
        let observed = match &ready {
            Ok(()) => rx.recv_timeout(Duration::from_secs(2)),
            Err(error) => Err(*error),
        };
        // Even the old blocking-fmt RED control must release the lock and join
        // the reporting thread, then retire the exact child before assertions.
        drop(held);
        let joined = worker.join();
        failed.0.retire(Duration::from_secs(10))?;
        let state = state_lock(job)?;
        let signalled = unsafe { WaitForSingleObject(state.root.as_raw_handle(), 0) };
        let empty = query_members(
            state.job.as_raw_handle(),
            Instant::now() + Duration::from_secs(1),
        )?
        .is_empty();
        drop(state);
        writeln!(
            log.file,
            "report_with_held_lock={}; worker_joined={}; root_signal={signalled}; empty_job={empty}",
            observed.is_ok(),
            joined.is_ok()
        )?;
        joined.map_err(|_| "reporting worker panicked")?;
        assert_eq!(signalled, WAIT_OBJECT_0);
        assert!(empty);
        ready?;
        let (failure, diagnostic) = observed?;
        let failure = failure.expect_err("held confirmation lock must time out");
        assert_eq!(failure.kind(), io::ErrorKind::TimedOut);
        assert!(diagnostic.contains("original startup failure"));
        assert!(diagnostic.contains("cleanup pending: true"));
        writeln!(
            log.file,
            "bounded diagnostic retained original cause and conservative pending state"
        )?;
        log.succeeded = true;
        Ok(())
    }

    #[test]
    fn test_windows_command_job_failed_spawn_keeps_cleanup_capability() -> TestResult {
        let mut log = TestLog::new("job-spawn-failure")?;
        for failed_step in [StartStep::Assign, StartStep::Resume] {
            let failed = match WindowsCommandJob::spawn_with(workload(), |step| {
                if step == failed_step {
                    Err(io::Error::other("injected startup operation failure"))
                } else {
                    Ok(())
                }
            }) {
                Err(error) => FailedWorkload(error),
                Ok(child) => {
                    let _cleanup = OwnedWorkload(child);
                    return Err(io::Error::other("injected startup unexpectedly succeeded").into());
                }
            };
            let job = failed
                .0
                .pending
                .as_ref()
                .ok_or_else(|| io::Error::other("failed allocation lost its capability"))?;
            {
                let state = state_lock(job)?;
                assert_eq!(
                    unsafe { WaitForSingleObject(state.root.as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
                writeln!(
                    log.file,
                    "{failed_step:?}: suspended root retained; assigned={}",
                    state.assigned
                )?;
            }
            let cleanup_error = job.terminate_and_wait_with(Duration::from_secs(5), |step| {
                if step == RetireStep::Terminate {
                    Err(io::Error::other("injected cleanup kill failure"))
                } else {
                    Ok(())
                }
            });
            assert!(cleanup_error.is_err());
            failed.0.retire(Duration::from_secs(5))?;
            assert_eq!(
                unsafe { WaitForSingleObject(state_lock(job)?.root.as_raw_handle(), 0) },
                WAIT_OBJECT_0
            );
            writeln!(log.file, "exact suspended root retired on retry")?;
        }
        log.succeeded = true;
        Ok(())
    }

    fn suspended_workload() -> TestResult<FailedWorkload> {
        match WindowsCommandJob::spawn_with(workload(), |step| {
            if step == StartStep::Resume {
                Err(io::Error::other("pause before resume"))
            } else {
                Ok(())
            }
        }) {
            Err(error) => Ok(FailedWorkload(error)),
            Ok(child) => {
                let _cleanup = OwnedWorkload(child);
                Err(io::Error::other("expected suspended startup failure").into())
            }
        }
    }

    #[test]
    fn test_windows_command_job_thread_discovery_fails_closed() -> TestResult {
        let mut log = TestLog::new("job-thread-identity")?;
        let failed = suspended_workload()?;
        let job = failed
            .0
            .pending
            .as_ref()
            .ok_or_else(|| io::Error::other("lost suspended ownership"))?;
        let state = state_lock(job)?;
        let pid = unsafe { GetProcessId(state.root.as_raw_handle()) };
        for failure in [ThreadStep::Snapshot, ThreadStep::Open, ThreadStep::Resume] {
            let result = resume_initial_thread_with(&state.root, pid, |step| {
                if step == failure {
                    Err(io::Error::other("injected thread discovery failure"))
                } else {
                    Ok(())
                }
            });
            writeln!(log.file, "{failure:?}: {result:?}")?;
            assert!(result.is_err());
            assert_eq!(
                unsafe { WaitForSingleObject(state.root.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
        }
        let mut unrelated_access = false;
        let mismatch = resume_initial_thread_with(&state.root, std::process::id(), |_| {
            unrelated_access = true;
            Ok(())
        });
        assert!(mismatch.is_err());
        assert!(
            !unrelated_access,
            "root mismatch must fail before enumeration/open/resume"
        );
        // Duplicate candidates must fail before any ResumeThread side effect.
        let thread = owned(unsafe {
            OpenThread(
                THREAD_QUERY_LIMITED_INFORMATION,
                0,
                windows_sys::Win32::System::Threading::GetCurrentThreadId(),
            )
        })?;
        let mut selected = None;
        retain_unique_thread(&mut selected, thread.try_clone()?)?;
        assert!(retain_unique_thread(&mut selected, thread).is_err());
        drop(state);
        failed.0.retire(Duration::from_secs(5))?;
        let state = state_lock(job)?;
        assert!(resume_initial_thread(&state.root, pid).is_err());
        assert!(state.retired);
        writeln!(
            log.file,
            "wrong-root, ambiguous-candidate, and already-dead root rejected; original capability retired"
        )?;
        log.succeeded = true;
        Ok(())
    }

    #[test]
    fn test_windows_command_job_dead_unassigned_root_and_lock_timeout() -> TestResult {
        let mut log = TestLog::new("job-dead-root")?;
        let failed = match WindowsCommandJob::spawn_with(workload(), |_| {
            Err(io::Error::other("before assignment"))
        }) {
            Err(error) => FailedWorkload(error),
            Ok(child) => {
                let _cleanup = OwnedWorkload(child);
                return Err(io::Error::other("expected startup failure").into());
            }
        };
        let job = failed.0.pending.as_ref().ok_or_else(|| io::Error::other("lost root"))?;
        let state = state_lock(job)?;
        let started = Instant::now();
        assert!(job.terminate_and_wait(Duration::from_millis(20)).is_err());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "retirement lock must respect its deadline"
        );
        assert_eq!(
            unsafe { TerminateProcess(state.root.as_raw_handle(), 1) },
            1
        );
        wait_until(&state.root, Instant::now() + Duration::from_secs(5))?;
        drop(state);
        failed.0.retire(Duration::from_secs(5))?;
        assert!(state_lock(job)?.retired);
        assert!(failed.0.to_string().contains("cleanup pending: false"));
        writeln!(
            log.file,
            "bounded lock timeout; already-dead exact unassigned root retired without destructive retry"
        )?;
        log.succeeded = true;
        Ok(())
    }

    #[test]
    fn test_windows_command_job_request_does_not_depend_on_retirement_proof() -> TestResult {
        let mut log = TestLog::new("job-request-versus-proof")?;
        for (poison, failure_step) in [
            (false, StartStep::Assign),
            (false, StartStep::Resume),
            (true, StartStep::Resume),
        ] {
            writeln!(
                log.file,
                "starting poison={poison}; startup failure={failure_step:?}"
            )?;
            log.file.flush()?;
            let failed = match WindowsCommandJob::spawn_with(workload(), |step| {
                if step == failure_step {
                    Err(io::Error::other("injected suspended startup failure"))
                } else {
                    Ok(())
                }
            }) {
                Err(error) => FailedWorkload(error),
                Ok(child) => {
                    let _owned = OwnedWorkload(child);
                    return Err(io::Error::other("startup unexpectedly succeeded").into());
                }
            };
            let job = failed
                .0
                .pending
                .as_ref()
                .ok_or_else(|| io::Error::other("lost pending owner"))?;
            let root = state_lock(job)?.root.clone();
            if poison {
                let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _state = job.0.lock().expect("unpoisoned fixture lock");
                    panic!("injected confirmation-lock poison");
                }));
                assert!(panic.is_err());
                assert!(job.terminate_and_wait(Duration::from_millis(20)).is_err());
                job.request_termination()?;
                wait_until(&root, Instant::now() + Duration::from_secs(5))?;
                assert!(!job.0.lock().unwrap_err().get_ref().retired);
                // Only the test repairs its deliberately poisoned proof mutex.
                // Production Drop never resets poison or claims confirmation.
                job.0.clear_poison();
            } else {
                let state = state_lock(job)?;
                let started = Instant::now();
                job.request_termination()?;
                assert!(started.elapsed() < Duration::from_secs(1));
                wait_until(&root, Instant::now() + Duration::from_secs(5))?;
                assert!(!state.retired, "termination request fabricated a receipt");
                drop(state);
            }
            for failure in [RetireStep::Capture, RetireStep::Wait] {
                assert!(
                    job.terminate_and_wait_with(Duration::from_secs(1), |step| {
                        if step == failure {
                            Err(io::Error::other("injected proof failure"))
                        } else {
                            Ok(())
                        }
                    })
                    .is_err()
                );
                assert!(!state_lock(job)?.retired);
            }
            failed.0.retire(Duration::from_secs(5))?;
            assert!(state_lock(job)?.retired);
            writeln!(
                log.file,
                "poison={poison}: exact process absent before retryable proof; final confirmed retirement"
            )?;
        }
        log.succeeded = true;
        Ok(())
    }

    /// `spawn_with_limits` installs `JOB_OBJECT_LIMIT_JOB_MEMORY` on the
    /// private Job before the root runs, the kernel enforces it (memory
    /// committed into a member process beyond the limit is refused, below it
    /// is granted), and the Job keeps `KILL_ON_JOB_CLOSE`: dropping every
    /// handle to it — without any termination request — kills every member.
    /// Commit is charged from outside with `VirtualAllocEx`, so the check does
    /// not depend on what the workload itself allocates:
    /// <https://learn.microsoft.com/windows/win32/api/memoryapi/nf-memoryapi-virtualallocex>.
    #[test]
    fn test_windows_command_job_limits_bound_job_memory_and_keep_kill_on_close() -> TestResult {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
        };
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        const LIMIT: usize = 64 * 1024 * 1024;
        let mut log = TestLog::new("job-limits-memory-kill-on-close")?;
        let child = match WindowsCommandJob::spawn_with_limits(
            workload(),
            WindowsJobLimits {
                job_memory_bytes: Some(LIMIT),
            },
        ) {
            Ok(child) => child,
            Err(error) => {
                writeln!(log.file, "spawn failed: {error}")?;
                drop(FailedWorkload(error));
                return Err("spawn_with_limits failed".into());
            }
        };
        let members = match wait_for_descendant(&child) {
            Ok(members) => members,
            Err(error) => {
                drop(OwnedWorkload(child));
                return Err(error);
            }
        };
        writeln!(log.file, "members: {members:?}")?;
        let (flags, limit) = {
            let state = state_lock(&child.control)?;
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned = 0u32;
            if unsafe {
                QueryInformationJobObject(
                    state.job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32,
                    &mut returned,
                )
            } == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            (info.BasicLimitInformation.LimitFlags, info.JobMemoryLimit)
        };
        writeln!(log.file, "limit flags {flags:#x}, job memory limit {limit}")?;
        assert_ne!(flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
        assert_ne!(flags & JOB_OBJECT_LIMIT_JOB_MEMORY, 0);
        assert_eq!(limit, LIMIT);

        let root = child.root_handle()?;
        let refused = unsafe {
            VirtualAllocEx(
                root.as_raw_handle(),
                std::ptr::null(),
                4 * LIMIT,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        let refusal = io::Error::last_os_error();
        writeln!(log.file, "commit of 4x the limit: {refused:?} ({refusal})")?;
        assert!(
            refused.is_null(),
            "the Job let a member exceed its memory limit"
        );
        let granted = unsafe {
            VirtualAllocEx(
                root.as_raw_handle(),
                std::ptr::null(),
                1024 * 1024,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        writeln!(log.file, "commit of 1 MiB: {granted:?}")?;
        assert!(!granted.is_null(), "a commit below the limit must succeed");
        unsafe { VirtualFreeEx(root.as_raw_handle(), granted, 0, MEM_RELEASE) };
        drop(root);

        // Exact process objects for every member, opened while they are
        // alive, so their exit is observed without trusting reusable PIDs.
        let mut watchers = Vec::new();
        for pid in &members {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, *pid) };
            watchers.push(owned(handle)?);
        }
        // No termination request: only the last Job handle closing.
        drop(child);
        for (pid, watcher) in members.iter().zip(&watchers) {
            let waited = unsafe { WaitForSingleObject(watcher.as_raw_handle(), 10_000) };
            writeln!(log.file, "member {pid}: wait result {waited}")?;
            assert_eq!(
                waited, WAIT_OBJECT_0,
                "member {pid} survived the last Job handle"
            );
        }
        log.succeeded = true;
        Ok(())
    }
}
