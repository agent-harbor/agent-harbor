// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows: verified launch under a share-mode lock, a private kill-on-close
//! Job, and thread-pool (not blocking-pool) root-exit observation.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};

use ah_proc_contain::windows::{WindowsCommandJob, WindowsJobLimits};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, INFINITE, RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEONLYONCE,
};

use super::{
    HostOptions, LaunchError, Launched, ProcessTree, RootExit, TreeContainment, command,
    hash_through, unreadable,
};
use crate::health::ExitStatusInfo;
use crate::plan::ChildPlan;
use crate::policy::Knob;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::watch;

/// How long a kill waits for the Job's processes to have exited.
const KILL_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

/// The verified executable, open with `FILE_SHARE_READ` only. Until it is
/// dropped (after `CreateProcess` mapped the image) nobody can write, delete,
/// rename or replace the file, or rename a directory above it.
pub(super) struct Staged {
    _lock: File,
}

pub(super) fn stage(plan: &ChildPlan) -> Result<Staged, LaunchError> {
    // A sharing violation (another process has the file open for writing),
    // or no handles or memory left, is passing (see `unreadable`).
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(plan.executable())
        .map_err(|error| unreadable(plan, &error))?;
    hash_through(plan, &mut file, |_| Ok(()))?;
    Ok(Staged { _lock: file })
}

pub(super) struct Tree {
    control: WindowsCommandJob,
    _waiter: RootWaiter,
}

pub(super) fn launch(
    plan: &ChildPlan,
    staged: Staged,
    options: HostOptions,
) -> Result<Launched, LaunchError> {
    launch_contained(plan, staged, options).map_err(LaunchError::Spawn)
}

fn launch_contained(
    plan: &ChildPlan,
    staged: Staged,
    _options: HostOptions,
) -> io::Result<Launched> {
    let memory = plan.policy().get(Knob::MemoryMaxBytes);
    let limits = WindowsJobLimits {
        job_memory_bytes: Some(usize::try_from(memory).unwrap_or(usize::MAX)),
    };
    let spawned = WindowsCommandJob::spawn_with_limits(command(plan, plan.executable()), limits);
    // The image is mapped (or the spawn failed): the lock has done its job.
    drop(staged);
    let mut process = match spawned {
        Ok(process) => process,
        Err(error) => {
            // A post-allocation failure retains a suspended process; it
            // must be retired before the error is reported.
            let _ = error.request_termination();
            for _ in 0..50 {
                if error.retire(Duration::from_millis(100)).is_ok() {
                    break;
                }
            }
            return Err(io::Error::other(error.to_string()));
        }
    };
    let control = process.control.clone();
    let retire_on_error = |error: io::Error| {
        let _ = control.terminate_and_wait(Duration::from_secs(10));
        error
    };
    let missing = || io::Error::other("contained child is missing a piped stdio handle");
    let stdin = process.stdin.take().ok_or_else(missing).and_then(ChildStdin::from_std);
    let stdout = process.stdout.take().ok_or_else(missing).and_then(ChildStdout::from_std);
    let stderr = process.stderr.take().ok_or_else(missing).and_then(ChildStderr::from_std);
    let (stdin, stdout, stderr) = match (stdin, stdout, stderr) {
        (Ok(stdin), Ok(stdout), Ok(stderr)) => (stdin, stdout, stderr),
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            return Err(retire_on_error(error));
        }
    };
    let (exit_tx, exit_rx) = watch::channel(None);
    let waiter = process
        .root_handle()
        .and_then(|root| RootWaiter::register(root, exit_tx))
        .map_err(retire_on_error)?;
    Ok(Launched {
        stdin,
        stdout,
        stderr,
        tree: Arc::new(ProcessTree {
            pid: process.id(),
            containment: TreeContainment::WindowsJob,
            exit: exit_rx,
            imp: Tree {
                control,
                _waiter: waiter,
            },
        }),
    })
}

impl Tree {
    /// Nothing to record: the Job keeps every descendant.
    pub(super) fn before_graceful_exit(&self) {}

    /// Terminate the Job and wait (bounded) until its processes have exited;
    /// returns whether that was confirmed. Termination is asynchronous on
    /// Windows, so a request alone proves nothing.
    pub(super) fn kill(&self) -> bool {
        match self.control.terminate_and_wait(KILL_CONFIRM_TIMEOUT) {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(component = "ah-plugin-host", %error, "Job termination unconfirmed");
                false
            }
        }
    }

    pub(super) async fn retire(&self, timeout: Duration) -> io::Result<()> {
        let control = self.control.clone();
        tokio::task::spawn_blocking(move || control.terminate_and_wait(timeout))
            .await
            .map_err(io::Error::other)?
    }
}

/// Observes the root's exit through the system thread pool's wait threads
/// (`RegisterWaitForSingleObject`, one pool thread waits on up to 63 objects)
/// instead of parking one blocking thread per child for its whole life:
/// <https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-registerwaitforsingleobject>.
struct RootWaiter {
    wait: HANDLE,
    context: *mut WaitContext,
}

struct WaitContext {
    process: OwnedHandle,
    exit: watch::Sender<Option<RootExit>>,
}

// SAFETY: `wait` is a registration handle and `context` is owned by this value
// and only shared with the pool callback, which reads it until
// `UnregisterWaitEx(…, INVALID_HANDLE_VALUE)` has returned in `Drop`.
unsafe impl Send for RootWaiter {}
// SAFETY: as above; no method takes `&self`.
unsafe impl Sync for RootWaiter {}

impl RootWaiter {
    fn register(process: OwnedHandle, exit: watch::Sender<Option<RootExit>>) -> io::Result<Self> {
        let context = Box::into_raw(Box::new(WaitContext { process, exit }));
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: `context` stays valid until Drop unregisters the wait and
        // waits for any running callback; the process handle it holds is the
        // object waited on.
        let registered = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                (*context).process.as_raw_handle(),
                Some(on_root_exit),
                context.cast::<c_void>(),
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        };
        if registered == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: registration failed, so no callback can reference it.
            drop(unsafe { Box::from_raw(context) });
            return Err(error);
        }
        Ok(Self { wait, context })
    }
}

/// Pool callback: the root process object was signalled (it exited).
unsafe extern "system" fn on_root_exit(context: *mut c_void, _timed_out: bool) {
    // SAFETY: registered with a live `WaitContext` that outlives the wait.
    let context = unsafe { &*context.cast::<WaitContext>() };
    let mut code = 0u32;
    // SAFETY: valid owned process handle.
    let status = (unsafe { GetExitCodeProcess(context.process.as_raw_handle(), &mut code) } != 0)
        .then_some(ExitStatusInfo {
            code: Some(i64::from(code)),
            signal: None,
        });
    context.exit.send_replace(Some(RootExit { status }));
}

impl Drop for RootWaiter {
    fn drop(&mut self) {
        // SAFETY: `INVALID_HANDLE_VALUE` makes the call wait for a running
        // callback, after which the context is no longer referenced. Drop never
        // runs on the callback itself (the callback holds no tree reference).
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.context));
        }
    }
}
