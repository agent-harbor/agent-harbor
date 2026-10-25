// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A contained workload runs under an atomic, fixed AH owner root whose
//! Windows Job and published private scope die with the run.
//!
//! This is the owner lifecycle only: atomic owner creation, owned/absent stdio
//! conversion, bounded exact retirement and the executable-boundary retry. It is
//! deliberately not an escaped-command broker. The owner's private local-daemon
//! IPC duty (serving shorter clients a fixed daemon operation) is not part of
//! this module yet; descendants that start services still inherit the owner's
//! Job and are retired with it.

use std::ffi::{OsStr, OsString};
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use ah_proc_contain::windows::{
    PrivateWorkloadScope, WindowsAtomicCommand, WindowsAtomicProcess, WindowsCommandJob,
    WindowsCommandSpawnError, WindowsEnvironment, WindowsStdio, current_private_service_scope,
};
use anyhow::{Context, Result};
use clap::Parser;

/// Explicit CLI/library boundary for a workload with private service roots.
pub const WORKLOAD_MODE: &str = "__ah_private_workload_v1";
const OWNER_MODE: &str = "__ah_private_workload_owner_v1";
const RETIREMENT_BUDGET: Duration = Duration::from_secs(10);

/// Bounded confirmation failed, so the original outcome is not yet exposable.
/// This error owns the exact Job for retry even after the waiting future ends.
/// Dropping it is only a kill-on-close fallback, never a retirement receipt.
#[derive(Debug)]
pub struct PrivateWorkloadRetirementError {
    outcome: Result<i32>,
    control: WindowsCommandJob,
    confirmation: std::io::Error,
}

impl PrivateWorkloadRetirementError {
    /// The original root/cancellation outcome, not a claim of completed cleanup.
    pub fn outcome(&self) -> &Result<i32> {
        &self.outcome
    }

    /// The most recent bounded confirmation failure.
    pub fn confirmation_error(&self) -> &std::io::Error {
        &self.confirmation
    }

    /// Retry the original exact owner. Failure returns the whole owner again;
    /// only successful physical confirmation releases the original outcome.
    pub fn retry(mut self, timeout: Duration) -> std::result::Result<Result<i32>, Self> {
        match self.control.terminate_and_wait(timeout) {
            Ok(()) => Ok(self.outcome),
            Err(error) => {
                self.confirmation = error;
                Err(self)
            }
        }
    }
}

impl std::fmt::Display for PrivateWorkloadRetirementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "private workload retirement unconfirmed: {}",
            self.confirmation
        )?;
        match &self.outcome {
            Ok(code) => write!(f, " (original exit status: {code})"),
            Err(error) => write!(f, " (original failure: {error:#})"),
        }
    }
}

impl std::error::Error for PrivateWorkloadRetirementError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.confirmation)
    }
}

/// One bounded executable-boundary retry. Libraries may instead retain and
/// retry the typed error under their own policy. An unresolved error still owns
/// its capability when returned; printing/dropping it never certifies cleanup.
pub fn retry_pending_retirement(result: Result<i32>, timeout: Duration) -> Result<i32> {
    let error = match result {
        Ok(code) => return Ok(code),
        Err(error) => error,
    };
    let error = match error.downcast::<PrivateWorkloadRetirementError>() {
        Ok(pending) => return pending.retry(timeout).map_err(anyhow::Error::new)?,
        Err(error) => error,
    };
    if let Some(startup) = error.downcast_ref::<WindowsCommandSpawnError>() {
        if let Err(confirmation) = startup.retire(timeout) {
            return Err(error).context(format!(
                "private workload startup retirement remains unconfirmed: {confirmation}"
            ));
        }
    }
    Err(error)
}

#[derive(Parser)]
struct WorkloadArgs {
    /// Existing specific directories whose private services die with this run.
    #[arg(long, required = true)]
    root: Vec<PathBuf>,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

/// Dispatch only the two exact workload modes. Ordinary CLI arguments retain
/// their existing parser. The library returns status after cleanup; only the
/// executable boundary decides how to expose an unsuccessful workload status.
/// Call only in a dedicated executable before starting application work. Native
/// stdio duplication must not overlap any legacy inheriting process launch.
/// AH's exact-mode dispatch does this before ordinary CLI/config/log startup;
/// idle Tokio workers do not create external processes.
pub fn maybe_run(
    arguments: &[OsString],
) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<i32>> + '_>>> {
    let mode = arguments.get(1)?;
    if mode != OsStr::new(WORKLOAD_MODE) && mode != OsStr::new(OWNER_MODE) {
        return None;
    }
    let parsed = WorkloadArgs::try_parse_from(
        std::iter::once(arguments[0].clone()).chain(arguments[2..].iter().cloned()),
    );
    // Keep both operation futures out of ordinary AH startup. The synchronous
    // exact-mode check precedes any future construction.
    Some(match parsed {
        Ok(args) if mode == OsStr::new(WORKLOAD_MODE) => Box::pin(run_workload(args)),
        Ok(args) => Box::pin(run_owner(args)),
        Err(error) => Box::pin(async move { Err(error.into()) }),
    })
}

async fn run_workload(mut args: WorkloadArgs) -> Result<i32> {
    args.root = args.root.iter().map(std::fs::canonicalize).collect::<std::io::Result<_>>()?;
    let scope = PrivateWorkloadScope::new(args.root.clone())?;
    let mut argv = vec![OsString::from(OWNER_MODE)];
    for root in &args.root {
        argv.push("--root".into());
        argv.push(root.as_os_str().to_owned());
    }
    argv.push("--".into());
    argv.extend(args.command);
    let command = WindowsAtomicCommand {
        executable: std::env::current_exe()?.canonicalize()?,
        args: argv,
        cwd: std::env::current_dir()?,
        environment: WindowsEnvironment::Inherit(vec![]),
        stdin: inherited_stdio(&std::io::stdin())?,
        stdout: inherited_stdio(&std::io::stdout())?,
        stderr: inherited_stdio(&std::io::stderr())?,
    };
    let process = match command.spawn_private_workload(scope) {
        Ok(process) => process,
        Err(error) => {
            if let Err(confirmation) = error.retire(RETIREMENT_BUDGET) {
                return Err(error).context(format!(
                    "private workload startup retirement unconfirmed: {confirmation}"
                ));
            }
            return Err(error.into());
        }
    };
    wait_workload(process, tokio::signal::ctrl_c()).await
}

// The cancellation source is injected only at this private wait seam. Actual
// process allocation, exact ownership, waiting and retirement remain real.
async fn wait_workload(
    process: WindowsAtomicProcess,
    cancellation: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<i32> {
    let mut cancellation = std::pin::pin!(cancellation);
    let outcome = loop {
        match process.try_wait() {
            Ok(Some(status)) => break Ok(status.code().unwrap_or(1)),
            Ok(None) => {}
            Err(error) => break Err(error.into()),
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
            signal = &mut cancellation => {
                break signal.context("wait for workload cancellation").map(|()| 130);
            }
        }
    };
    finish_workload(process, outcome, RETIREMENT_BUDGET)
}

/// Keep the original outcome behind the exact cleanup owner until physical
/// confirmation succeeds. The caller selects a bounded confirmation budget;
/// production uses RETIREMENT_BUDGET, while tests exercise the same transfer
/// with a real zero-budget deadline rather than constructing a synthetic error.
fn finish_workload(
    process: WindowsAtomicProcess,
    outcome: Result<i32>,
    timeout: Duration,
) -> Result<i32> {
    if let Err(confirmation) = process.control.terminate_and_wait(timeout) {
        return Err(PrivateWorkloadRetirementError {
            outcome,
            control: process.control,
            confirmation,
        }
        .into());
    }
    outcome
}

/// Use the public handle traits, never Rust's opaque Stdio layout. Detached
/// Windows processes may expose null/INVALID_HANDLE_VALUE standard handles;
/// treat those absent streams as the native null device. Other clone errors
/// are real failures and occur before any owner allocation.
/// <https://doc.rust-lang.org/std/io/struct.Stdin.html#windows-portability-considerations>
fn inherited_stdio(stream: &(impl AsHandle + AsRawHandle)) -> std::io::Result<WindowsStdio> {
    let raw = stream.as_raw_handle();
    if raw.is_null() || raw == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Ok(WindowsStdio::Null);
    }
    Ok(WindowsStdio::Handle(
        stream.as_handle().try_clone_to_owned()?,
    ))
}

/// The fixed owner root: it must be the exact published scope witness, then
/// runs the caller's command as an ordinary descendant of the owner Job and
/// reports its status. The parent retires the whole Job afterwards.
async fn run_owner(args: WorkloadArgs) -> Result<i32> {
    let access = current_private_service_scope(&args.root)?
        .context("private workload owner has no published scope")?;
    access.require_current_process_is_owner()?;
    access.require_cold_start_owner()?;
    let mut command = tokio::process::Command::new(&args.command[0]);
    command
        .args(&args.command[1..])
        .kill_on_drop(true)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let mut workload = command.spawn().context("spawn contained workload")?;
    Ok(workload.wait().await?.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use std::io::Write;
    use std::path::Path;

    fn with_log(name: &str, test: impl FnOnce(&mut std::fs::File) -> Result<()>) -> Result<()> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/private-workload-protocol");
        std::fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let mut file = std::fs::File::create(&path)?;
        writeln!(file, "starting {name}")?;
        file.flush()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&mut file)));
        match result {
            Ok(Ok(())) => {
                file.flush()?;
                Ok(())
            }
            Ok(Err(error)) => {
                writeln!(file, "FAILED: {error:#}")?;
                file.flush()?;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "private workload test: {} ({} bytes)",
                    path.display(),
                    file.metadata()?.len()
                );
                Err(error)
            }
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic");
                let _ = writeln!(file, "PANIC: {message}");
                let _ = file.flush();
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "private workload test: {} ({} bytes)",
                    path.display(),
                    file.metadata().map_or(0, |m| m.len())
                );
                std::panic::resume_unwind(payload)
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_private_workload_absent_stdio_never_borrows_invalid_handle() -> Result<()> {
        struct Absent(std::os::windows::io::RawHandle);
        impl AsRawHandle for Absent {
            fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
                self.0
            }
        }
        impl AsHandle for Absent {
            fn as_handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
                panic!("must classify absent stdio before borrowing")
            }
        }
        with_log("absent-stdio", |log| {
            for raw in [
                std::ptr::null_mut(),
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
            ] {
                assert!(matches!(inherited_stdio(&Absent(raw))?, WindowsStdio::Null));
            }
            let duplicate = inherited_stdio(log)?;
            let WindowsStdio::Handle(duplicate) = duplicate else {
                panic!("valid file discarded")
            };
            assert_ne!(duplicate.as_raw_handle(), log.as_raw_handle());
            let mut flags = 0;
            assert_ne!(
                unsafe {
                    windows_sys::Win32::Foundation::GetHandleInformation(
                        duplicate.as_raw_handle(),
                        &mut flags,
                    )
                },
                0
            );
            assert_eq!(
                flags & windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT,
                0
            );
            writeln!(
                log,
                "null/invalid streams map to NUL; valid file duplicate is owned and noninheritable"
            )?;
            Ok(())
        })
    }

    fn live_atomic_fixture(root: &Path) -> Result<WindowsAtomicProcess> {
        let executable =
            PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot absent")?)
                .join("System32/cmd.exe")
                .canonicalize()?;
        let command = WindowsAtomicCommand {
            executable,
            args: ["/D", "/C", "ping -n 30 127.0.0.1 >nul"].map(Into::into).to_vec(),
            cwd: root.canonicalize()?,
            environment: WindowsEnvironment::Inherit(vec![]),
            stdin: WindowsStdio::Null,
            stdout: WindowsStdio::Null,
            stderr: WindowsStdio::Null,
        };
        match command.spawn_private_workload(PrivateWorkloadScope::new(vec![root.canonicalize()?])?)
        {
            Ok(process) => Ok(process),
            Err(error) => {
                if let Err(cleanup) = error.retire(RETIREMENT_BUDGET) {
                    return Err(error)
                        .context(format!("fixture startup cleanup unconfirmed: {cleanup}"));
                }
                Err(error.into())
            }
        }
    }

    fn exact_fixture_root(
        process: &WindowsAtomicProcess,
    ) -> Result<std::os::windows::io::OwnedHandle> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process.id()) };
        anyhow::ensure!(
            !raw.is_null(),
            "retain exact fixture root: {}",
            std::io::Error::last_os_error()
        );
        Ok(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) })
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_private_workload_cancellation_and_signal_error_retire_atomic_owner() -> Result<()> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        with_log("cancellation-owned", |log| {
            let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            for signal_error in [false, true] {
                let directory = tempfile::tempdir()?;
                let process = live_atomic_fixture(directory.path())?;
                let control = process.control.clone();
                let observed = (|| -> Result<_> {
                    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process.id()) };
                    anyhow::ensure!(
                        !raw.is_null(),
                        "open live fixture: {}",
                        std::io::Error::last_os_error()
                    );
                    let exact = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) };
                    let signal = if signal_error {
                        Err(std::io::Error::other("fixture cancellation source failed"))
                    } else {
                        Ok(())
                    };
                    let outcome =
                        runtime.block_on(wait_workload(process, std::future::ready(signal)));
                    let signalled_before_fallback =
                        unsafe { WaitForSingleObject(exact.as_raw_handle(), 0) };
                    Ok((outcome, signalled_before_fallback))
                })();
                control.terminate_and_wait(RETIREMENT_BUDGET)?;
                let (outcome, signalled) = observed?;
                assert_eq!(signalled, windows_sys::Win32::Foundation::WAIT_OBJECT_0);
                if signal_error {
                    assert!(
                        format!("{:#}", outcome.expect_err("signal source must fail"))
                            .contains("fixture cancellation source failed")
                    );
                } else {
                    assert_eq!(outcome?, 130);
                }
                writeln!(
                    log,
                    "signal_error={signal_error}; exact root signalled before fallback; original outcome retained"
                )?;
            }
            drop(runtime);
            Ok(())
        })
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_private_workload_retirement_error_keeps_outcome_and_exact_retry() -> Result<()> {
        with_log("pending-outcome-retry", |log| {
            for code in [Some(0), Some(37), Some(130), None] {
                let directory = tempfile::tempdir()?;
                let process = live_atomic_fixture(directory.path())?;
                let fallback = process.control.clone();
                let exact = match exact_fixture_root(&process) {
                    Ok(exact) => exact,
                    Err(error) => {
                        fallback.terminate_and_wait(RETIREMENT_BUDGET)?;
                        return Err(error);
                    }
                };
                let original = code.ok_or_else(|| anyhow::anyhow!("original wait failure"));
                // Capture, then clean up even if the expected bounded failure
                // regresses; assertions cannot strand this test's live owner.
                let observed = (|| -> Result<_> {
                    let initial_signal = unsafe {
                        windows_sys::Win32::System::Threading::WaitForSingleObject(
                            exact.as_raw_handle(),
                            0,
                        )
                    };
                    writeln!(
                        log,
                        "original={code:?}; before initial ZERO root_signal={initial_signal}"
                    )?;
                    let initial = match finish_workload(process, original, Duration::ZERO) {
                        Err(error) => error.downcast::<PrivateWorkloadRetirementError>()?,
                        Ok(_) => {
                            bail!("zero-budget initial owner retirement unexpectedly confirmed")
                        }
                    };
                    let initial_kind = initial.confirmation_error().kind();
                    match initial.retry(Duration::ZERO) {
                        Err(pending) => {
                            let pending_signal = unsafe {
                                windows_sys::Win32::System::Threading::WaitForSingleObject(
                                    exact.as_raw_handle(),
                                    0,
                                )
                            };
                            writeln!(
                                log,
                                "original={code:?}; after second ZERO pending root_signal={pending_signal}"
                            )?;
                            let diagnostic = pending.to_string();
                            let kind = pending.confirmation_error().kind();
                            let original_code = pending.outcome().as_ref().ok().copied();
                            let outcome =
                                retry_pending_retirement(Err(pending.into()), RETIREMENT_BUDGET);
                            let signal_before_fallback = unsafe {
                                windows_sys::Win32::System::Threading::WaitForSingleObject(
                                    exact.as_raw_handle(),
                                    0,
                                )
                            };
                            writeln!(
                                log,
                                "original={code:?}; after boundary retry BEFORE fallback root_signal={signal_before_fallback}"
                            )?;
                            Ok((
                                initial_signal,
                                pending_signal,
                                initial_kind,
                                diagnostic,
                                kind,
                                original_code,
                                outcome,
                                signal_before_fallback,
                            ))
                        }
                        Ok(_) => Err(anyhow::anyhow!(
                            "zero-budget live owner unexpectedly confirmed"
                        )),
                    }
                })();
                fallback.terminate_and_wait(RETIREMENT_BUDGET)?;
                let (
                    initial_signal,
                    pending_signal,
                    initial_kind,
                    diagnostic,
                    kind,
                    original_code,
                    outcome,
                    signalled,
                ) = observed?;
                assert_eq!(initial_signal, windows_sys::Win32::Foundation::WAIT_TIMEOUT);
                assert_eq!(pending_signal, windows_sys::Win32::Foundation::WAIT_TIMEOUT);
                assert_eq!(signalled, windows_sys::Win32::Foundation::WAIT_OBJECT_0);
                assert_eq!(initial_kind, std::io::ErrorKind::TimedOut);
                assert!(diagnostic.contains("retirement unconfirmed"));
                assert_eq!(kind, std::io::ErrorKind::TimedOut);
                assert_eq!(original_code, code);
                match code {
                    Some(code) => assert_eq!(outcome?, code),
                    None => assert_eq!(outcome.unwrap_err().to_string(), "original wait failure"),
                }
                writeln!(
                    log,
                    "original={code:?}; production initial confirmation and retry deadlines retained exact owner; executable-boundary retry signalled exact root before fallback and confirmed original outcome"
                )?;
            }
            Ok(())
        })
    }
}
