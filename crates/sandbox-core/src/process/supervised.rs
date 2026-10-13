// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Captured, asynchronously supervised sandbox execution.
//!
//! [`ProcessManager::exec_as_pid1_status`] is a blocking, interactive
//! launcher: the workload shares the caller's terminal and the call returns
//! when it exits. A delegated agent session needs the opposite: start a
//! command, keep serving other sessions, read its stdout/stderr and exit
//! status, and be able to stop it (or have it stopped by a deadline). That is
//! [`ProcessManager::spawn_captured`], which returns a [`SandboxedChild`].
//!
//! # How a sandbox is supervised
//!
//! Each sandbox gets a dedicated OS thread that forks it (so the first
//! child's `PR_SET_PDEATHSIG` is tied to a thread that lives exactly as long
//! as the sandbox) and waits for it. The first child runs in a session of its
//! own, so its PID is also the process-group id of it and of the PID-namespace
//! init it forks; [`SandboxedChild::kill`] signals both. The init is also
//! armed to die with the first child. Killing the namespace init makes the
//! kernel kill every other process in the namespace, so one `kill` tears the
//! whole sandbox down.
//!
//! The thread waits with `waitid(WNOWAIT)` first, marks the child as exited
//! under the same lock [`SandboxedChild::kill`] takes, and only then reaps
//! it. A kill therefore can never hit a recycled PID.
//!
//! # Output capture
//!
//! stdout and stderr are pipes drained concurrently by two tasks on the
//! caller's Tokio runtime (so a chatty workload never blocks on a full pipe).
//! The tasks do not rely on end-of-file: a concurrently launched sandbox's
//! long-lived first child can hold a copy of the write ends (it forked while
//! they were open). Instead, once the sandbox has been reaped (every process
//! that could write is gone) they drain what is buffered and finish.
//! Output is collected in memory without a size limit, like
//! `std::process::Command::output`.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nix::unistd::Pid;
use tokio::io::AsyncReadExt;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use super::{ChildStdio, ProcessManager};
use crate::Result;
use crate::error::Error;

/// How a captured sandbox run ended.
#[derive(Debug, Clone)]
pub struct SandboxOutput {
    /// The command's exit status. A signal death of the workload is reported
    /// as exit code `128 + signal` (the sandbox's first child propagates it
    /// that way); a killed sandbox reports `SIGKILL` (or `128 + 9`).
    pub status: ExitStatus,
    /// Everything the sandbox wrote to stdout.
    pub stdout: Vec<u8>,
    /// Everything the sandbox wrote to stderr, including diagnostics of a
    /// sandbox setup step that failed (the launch fails closed with exit 1).
    pub stderr: Vec<u8>,
    /// Whether the deadline passed and the sandbox was killed.
    pub timed_out: bool,
}

impl SandboxOutput {
    /// Whether the command exited with status 0 (and did not time out).
    pub fn success(&self) -> bool {
        self.status.success() && !self.timed_out
    }

    /// The exit code, or `None` for a signal death.
    pub fn code(&self) -> Option<i32> {
        self.status.code()
    }

    /// Best-effort UTF-8 view of stdout.
    pub fn stdout_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }

    /// Best-effort UTF-8 view of stderr.
    pub fn stderr_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stderr)
    }
}

/// A running sandbox started by [`ProcessManager::spawn_captured`].
///
/// Dropping it while the sandbox runs kills the sandbox (like
/// `tokio::process::Command::kill_on_drop(true)`), including when a
/// `wait_with_output*` future is cancelled; its supervisor thread still reaps
/// it, so nothing is leaked.
pub struct SandboxedChild {
    /// Host PID of the sandbox's first child; also its process-group id.
    pid: Pid,
    /// Set (under the lock) once the first child has exited, before it is
    /// reaped; [`Self::kill`] checks it under the same lock.
    exited: Arc<Mutex<bool>>,
    /// The exit status, sent by the supervisor thread after reaping.
    status: Option<oneshot::Receiver<Result<ExitStatus>>>,
    stdout: Option<JoinHandle<std::io::Result<Vec<u8>>>>,
    stderr: Option<JoinHandle<std::io::Result<Vec<u8>>>>,
}

impl std::fmt::Debug for SandboxedChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxedChild").field("pid", &self.pid).finish_non_exhaustive()
    }
}

impl SandboxedChild {
    /// Host PID of the sandbox's first child (the process that supervises
    /// the PID namespace). The workload itself is PID 1 of its namespace.
    pub fn id(&self) -> u32 {
        self.pid.as_raw() as u32
    }

    /// Kill the whole sandbox (`SIGKILL`). Idempotent: killing a sandbox that
    /// has already exited is `Ok(())`. Use one of the `wait_*` methods
    /// afterwards to collect the status and output.
    pub fn kill(&self) -> Result<()> {
        // A poisoned lock only means a supervisor thread panicked while
        // holding it; the boolean is still meaningful.
        let exited = self.exited.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *exited {
            return Ok(());
        }
        // The first child is not yet reaped, so `pid` still names it (and
        // its process group, which it leads after `setsid`). The group kill
        // reaches the PID-namespace init; ESRCH just means a target is
        // already gone (e.g. the group does not exist before `setsid` ran).
        for (target, what) in [
            (self.pid.as_raw(), "process"),
            (-self.pid.as_raw(), "group"),
        ] {
            // SAFETY: plain kill(2) with a constant signal.
            let rc = unsafe { nix::libc::kill(target, nix::libc::SIGKILL) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(nix::libc::ESRCH) {
                    return Err(Error::Execution(format!(
                        "failed to kill sandbox {what} {}: {err}",
                        self.pid
                    )));
                }
            }
        }
        debug!(pid = %self.pid, "sandbox killed");
        Ok(())
    }

    /// Wait for the sandbox to exit and collect its status and output.
    pub async fn wait_with_output(mut self) -> Result<SandboxOutput> {
        self.wait_inner(None).await
    }

    /// Like [`wait_with_output`](Self::wait_with_output), but kill the
    /// sandbox once `timeout` has elapsed. The output collected until then
    /// is returned, with [`SandboxOutput::timed_out`] set.
    pub async fn wait_with_output_timeout(mut self, timeout: Duration) -> Result<SandboxOutput> {
        self.wait_inner(Some(timeout)).await
    }

    async fn wait_inner(&mut self, timeout: Option<Duration>) -> Result<SandboxOutput> {
        let mut status_rx = self
            .status
            .take()
            .ok_or_else(|| Error::Execution("sandbox was already waited for".to_string()))?;
        let mut timed_out = false;
        let reported = match timeout {
            None => (&mut status_rx).await,
            Some(limit) => match tokio::time::timeout(limit, &mut status_rx).await {
                Ok(reported) => reported,
                Err(_elapsed) => {
                    timed_out = true;
                    debug!(pid = %self.pid, ?limit, "sandbox deadline passed; killing it");
                    self.kill()?;
                    (&mut status_rx).await
                }
            },
        };
        let status = reported.map_err(|_| {
            Error::Execution("sandbox supervisor thread ended without reporting a status".into())
        })??;
        let stdout = join_output(self.stdout.take(), "stdout").await?;
        let stderr = join_output(self.stderr.take(), "stderr").await?;
        Ok(SandboxOutput {
            status,
            stdout,
            stderr,
            timed_out,
        })
    }
}

impl Drop for SandboxedChild {
    fn drop(&mut self) {
        // Keyed on `exited`, not on whether a wait has started: a
        // `wait_with_output*` future dropped mid-wait (cancelled by a
        // `select!` or an outer timeout) has already taken the status
        // receiver, and must still not leave the sandbox running. `kill` is
        // a no-op once the sandbox has exited.
        if let Err(e) = self.kill() {
            warn!(pid = %self.pid, error = %e, "failed to kill a dropped sandbox");
        }
    }
}

async fn join_output(
    task: Option<JoinHandle<std::io::Result<Vec<u8>>>>,
    stream: &str,
) -> Result<Vec<u8>> {
    let Some(task) = task else {
        return Ok(Vec::new());
    };
    task.await
        .map_err(|e| Error::Execution(format!("sandbox {stream} reader failed: {e}")))?
        .map_err(|e| Error::Execution(format!("reading sandbox {stream}: {e}")))
}

/// Create a pipe with both ends close-on-exec.
fn cloexec_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as nix::libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors pipe2 writes.
    let rc = unsafe { nix::libc::pipe2(fds.as_mut_ptr(), nix::libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: pipe2 succeeded, so both are fresh descriptors we now own.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Read a pipe until end-of-file, or until the sandbox has been reaped and
/// what is buffered has been drained (see the module docs for why EOF alone
/// is not enough).
async fn collect_output(
    fd: OwnedFd,
    mut reaped: watch::Receiver<bool>,
) -> std::io::Result<Vec<u8>> {
    let mut pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(fd)?;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        tokio::select! {
            biased;
            read = pipe.read(&mut buf) => match read? {
                0 => return Ok(out),
                n => out.extend_from_slice(&buf[..n]),
            },
            // An error means the supervisor thread is gone, which also means
            // it will never report: treat it like "reaped" and drain.
            _ = reaped.wait_for(|reaped| *reaped) => {
                drain_nonblocking(pipe.as_raw_fd(), &mut buf, &mut out)?;
                return Ok(out);
            }
        }
    }
}

/// Read everything currently buffered in the (non-blocking) pipe `fd`.
///
/// This deliberately bypasses Tokio's `try_read`: that consults the
/// reactor's cached readiness and reports `WouldBlock` without calling
/// `read(2)` when the reactor has not yet seen the pipe become readable, so
/// output written just before the sandbox exited would be lost. A direct
/// `read(2)` sees the kernel's buffer as it is.
fn drain_nonblocking(
    fd: std::os::fd::RawFd,
    buf: &mut [u8],
    out: &mut Vec<u8>,
) -> std::io::Result<()> {
    loop {
        match nix::unistd::read(fd, buf) {
            Ok(0) => return Ok(()),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(nix::errno::Errno::EAGAIN) => return Ok(()),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(std::io::Error::from(e)),
        }
    }
}

/// Block until `pid` has exited, without reaping it (`WNOWAIT`), so its PID
/// stays reserved while [`SandboxedChild::kill`] may still use it.
fn wait_for_exit_without_reaping(pid: Pid) -> std::io::Result<()> {
    loop {
        // SAFETY: `info` is a properly sized, zeroed siginfo_t out-parameter.
        let mut info: nix::libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            nix::libc::waitid(
                nix::libc::P_PID,
                pid.as_raw() as nix::libc::id_t,
                &mut info,
                nix::libc::WEXITED | nix::libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

impl ProcessManager {
    /// Launch the sandbox without blocking, capturing its stdout and stderr.
    ///
    /// This is the programmatic counterpart of
    /// [`exec_as_pid1_status`](Self::exec_as_pid1_status) for callers that
    /// manage sessions: it returns once the sandbox is set up and running
    /// (setup errors that the parent can observe, such as invalid options or
    /// a failed UID mapping, are returned here), and the returned
    /// [`SandboxedChild`] waits for it, kills it or times it out.
    ///
    /// The sandbox always runs in a session of its own (no controlling
    /// terminal; stdin is `/dev/null`) and dies with its supervisor. It must
    /// be called from within a Tokio runtime, which drives the output
    /// readers.
    pub async fn spawn_captured(self) -> Result<SandboxedChild> {
        // std opens with O_CLOEXEC; the child dup2()s it onto stdin.
        let stdin = std::fs::File::open("/dev/null")?;
        self.spawn_captured_with_stdin(stdin).await
    }

    /// [`spawn_captured`](Self::spawn_captured) with the sandboxed command's
    /// stdin read from `stdin` instead of `/dev/null`.
    ///
    /// The file is opened by the caller, outside the sandbox, so it may lie in
    /// a path the sandbox cannot see: a protocol request handed to a confined
    /// process is the intended use. The descriptor is duplicated onto the
    /// child's stdin, and the caller's copy is closed once the sandbox is
    /// launched.
    pub async fn spawn_captured_with_stdin(self, stdin: std::fs::File) -> Result<SandboxedChild> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(Error::Execution(
                "spawn_captured must be called from within a Tokio runtime".to_string(),
            ));
        }

        let (stdout_read, stdout_write) = cloexec_pipe()?;
        let (stderr_read, stderr_write) = cloexec_pipe()?;
        let stdin = OwnedFd::from(stdin);

        let manager = self.with_supervised_lifecycle();
        let exited = Arc::new(Mutex::new(false));
        let (launch_tx, launch_rx) = oneshot::channel::<Result<Pid>>();
        let (status_tx, status_rx) = oneshot::channel::<Result<ExitStatus>>();
        let (reaped_tx, reaped_rx) = watch::channel(false);

        let thread_exited = Arc::clone(&exited);
        std::thread::Builder::new()
            .name("ah-sandbox-supervisor".to_string())
            .spawn(move || {
                let stdio = ChildStdio {
                    stdin: Some(stdin.as_raw_fd()),
                    stdout: Some(stdout_write.as_raw_fd()),
                    stderr: Some(stderr_write.as_raw_fd()),
                };
                let launched = manager.launch(&stdio);
                // The children hold their own copies now; ours must not keep
                // the pipes open.
                drop((stdin, stdout_write, stderr_write));
                let launched = match launched {
                    Ok(launched) => launched,
                    Err(e) => {
                        let _ = launch_tx.send(Err(e));
                        let _ = reaped_tx.send(true);
                        return;
                    }
                };
                let pid = launched.child;
                if launch_tx.send(Ok(pid)).is_err() {
                    // The caller stopped waiting for the launch (its future
                    // was dropped), so nobody will ever stop this sandbox.
                    warn!(%pid, "sandbox launched for a caller that went away; killing it");
                    // SAFETY: kill(2) on our own unreaped child and its group.
                    unsafe {
                        nix::libc::kill(pid.as_raw(), nix::libc::SIGKILL);
                        nix::libc::kill(-pid.as_raw(), nix::libc::SIGKILL);
                    }
                }
                if let Err(e) = wait_for_exit_without_reaping(pid) {
                    warn!(%pid, error = %e, "waitid(WNOWAIT) on the sandbox failed; reaping directly");
                }
                *thread_exited.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
                let status = manager.reap(launched);
                let _ = reaped_tx.send(true);
                let _ = status_tx.send(status);
            })
            .map_err(|e| {
                Error::Execution(format!("failed to start the sandbox supervisor thread: {e}"))
            })?;

        let stdout = tokio::spawn(collect_output(stdout_read, reaped_rx.clone()));
        let stderr = tokio::spawn(collect_output(stderr_read, reaped_rx));

        let launched = launch_rx.await.map_err(|_| {
            Error::Execution("sandbox supervisor thread ended during launch".to_string())
        });
        match launched {
            Ok(Ok(pid)) => Ok(SandboxedChild {
                pid,
                exited,
                status: Some(status_rx),
                stdout: Some(stdout),
                stderr: Some(stderr),
            }),
            Ok(Err(e)) | Err(e) => {
                stdout.abort();
                stderr.abort();
                Err(e)
            }
        }
    }
}
