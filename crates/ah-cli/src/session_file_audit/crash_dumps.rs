// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeping a dying audit process from writing its memory to disk.
//!
//! A worker's memory holds the sessions it reads, and a worker dying is an
//! expected event here: it is how a converter panic ends in a
//! `panic = "abort"` release build, and how a fault in C code (SQLite,
//! SQLCipher) ends any build. The operating system's crash reporting would
//! write that memory, real transcript content, to disk, which the audit must
//! never do.
//!
//! The parent (`ah session-file audit` itself) holds some of it too: while
//! it plans, discovery opens the multi-session stores (OpenCode's
//! `opencode.db`, Goose's `sessions.db`, the Cursor and AntiGravity stores,
//! Zed's `threads.db` and legacy LMDB store, and Zed's text threads) to list
//! their sessions and read each row's working directory and version, and
//! SQLite keeps the pages it read cached. So the parent takes the same in-process
//! guards ([`keep_crashes_from_dumping`]) before it opens any store, and
//! keeps them until it exits. It changes nothing else: an error still ends
//! the audit with its message and a non-zero exit, and a parent panic is
//! still printed by the usual hook. Only the parent has no job object, as
//! nothing outside it could hold one for it.
//!
//! # Unix
//!
//! `RLIMIT_CORE` 0, and on Linux `PR_SET_DUMPABLE` 0 (a core-dump pipe
//! handler such as `systemd-coredump` is not bound by `RLIMIT_CORE` on every
//! kernel). Workers die by signal, which the parent reports as
//! `signal-<n>`.
//!
//! # Windows
//!
//! Windows Error Reporting (WER) collects a crash. Its `LocalDumps` key
//! (HKLM, so set by an administrator; <https://learn.microsoft.com/windows/win32/wer/collecting-user-mode-dumps>)
//! makes it write a dump to a folder, a *full* memory dump with
//! `DumpType=2`, and it queues a report under
//! `%ProgramData%\Microsoft\Windows\WER` either way. On eli-pc (FSA2w,
//! 2026-10-23), with `DumpFolder=C:\Dumps` and `DumpType=2`, a process
//! started from PowerShell left an 11 MB dump in `C:\Dumps` and an
//! `AppCrash_*` report in `ReportArchive` for each of: a write through an
//! invalid pointer (0xC0000005), a stack overflow (0xC00000FD),
//! `std::process::abort` and a `panic = "abort"` panic (both `__fastfail`,
//! 0xC0000409), the C runtime's `abort` (0xC0000409) and a double
//! `HeapFree` (heap corruption, 0xC0000374).
//!
//! What stops it, measured the same way, without registry writes or
//! administrator rights:
//!
//! - **`SetErrorMode(SEM_NOGPFAULTERRORBOX)` in the worker.** "The system
//!   does not invoke Windows Error Reporting"
//!   (<https://learn.microsoft.com/windows/win32/api/errhandlingapi/nf-errhandlingapi-seterrormode>).
//!   Measured: no dump, no report and no Application event for *every* case
//!   above, the fail-fast ones included. That matters most, because a
//!   fail-fast termination bypasses every in-process handler: "no exception
//!   handlers are invoked because the program is expected to be in a
//!   corrupted state" (<https://learn.microsoft.com/cpp/intrinsics/fastfail>,
//!   and <https://learn.microsoft.com/windows/win32/api/errhandlingapi/nf-errhandlingapi-raisefailfastexception>:
//!   it "invokes Windows Error Reporting, if Windows Error Reporting is
//!   enabled"). The error mode is the only thing found that the fail-fast
//!   path honours. It is inherited by child processes, which is also why a
//!   test must not trust the mode it was started with: Git Bash (MSYS)
//!   starts its children with `SEM_FAILCRITICALERRORS |
//!   SEM_NOGPFAULTERRORBOX` already set, PowerShell does not, so an audit
//!   run from Git Bash showed no dump without any of this.
//! - **An unhandled-exception filter that ends the process**
//!   (`SetUnhandledExceptionFilter`,
//!   <https://learn.microsoft.com/windows/win32/api/errhandlingapi/nf-errhandlingapi-setunhandledexceptionfilter>).
//!   `UnhandledExceptionFilter` calls it before it would hand the exception
//!   to WER, and it calls `TerminateProcess` with [`FAULT_EXIT_BASE`] plus
//!   the exception code's low 16 bits. That is a second guard for hardware
//!   faults, and it tells the parent the worker died through it: a dead
//!   worker reports `fault-access-violation`, not a bare 0xC0000005 that
//!   WER may have seen. It runs on the faulting thread, a stack overflow
//!   included: the Rust runtime reserves a stack guarantee
//!   (`SetThreadStackGuarantee`) on the threads it starts.
//! - **The panic hook ends the process** in a `panic = "abort"` build, with
//!   [`PANICKED_EXIT_CODE`], once it has reported the panic's location. A
//!   release-build panic so never becomes a fail-fast at all.
//! - **The parent puts each worker in a job object** with
//!   `JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION` and
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
//!   (<https://learn.microsoft.com/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information>).
//!   Measured: it keeps WER away from an unhandled SEH exception even after
//!   the worker reset its error mode to 0 and removed its filter (the
//!   process then ends with the raw exception code, reported as
//!   `exception-<name>`), but **not** from a fail-fast termination, which
//!   left a dump inside such a job. So it backs up the filter, not the error
//!   mode. `KILL_ON_JOB_CLOSE` also ends a worker the parent can no longer
//!   kill (the parent itself was killed).
//!
//! Each guard is set again before every job, in case code the worker ran
//! changed the error mode or the filter.
//!
//! Rejected: `WerAddExcludedApplication` writes the registry and excludes
//! the image for every process of that name, `ah` itself included; and
//! `LocalDumps` are "configured and controlled independently of the rest
//! of the WER infrastructure", so an exclusion is not documented to stop
//! them. `WerSetFlags` (`WER_FAULT_REPORTING_NO_UI`,
//! `WER_FAULT_REPORTING_FLAG_NOHEAP`) shapes WER's own report, not whether a
//! `LocalDumps` dump is written. `WerRegisterExcludedMemoryBlock` excludes
//! named blocks only, never the heap the sessions are read into.
//!
//! Not covered, and not coverable from the process:
//!
//! - code inside the worker clearing `SEM_NOGPFAULTERRORBOX` during a job
//!   and then failing fast in the same job (an SEH fault is still caught by
//!   the filter or the job);
//! - a debugger attached to the worker, a dump taken of the live process
//!   (Task Manager, ProcDump), and administrator-configured monitoring such
//!   as the Image File Execution Options `SilentProcessExit` dumps, which
//!   fire on any termination, `TerminateProcess` included;
//! - memory paged or hibernated to disk, and a kernel crash dump.

/// The exit code of a worker whose panic hook ended it (Windows,
/// `panic = "abort"` builds). An NTSTATUS-shaped value with the customer
/// bit set, so that no Windows status and no `exit()` of ours is mistaken
/// for it.
#[cfg(windows)]
pub(crate) const PANICKED_EXIT_CODE: u32 = 0xE0AD_0001;

/// A worker that the unhandled-exception filter ended exits with this plus
/// the low 16 bits of the exception code (0xE0AE0005 for an access
/// violation).
#[cfg(windows)]
pub(crate) const FAULT_EXIT_BASE: u32 = 0xE0AE_0000;

/// `STATUS_STACK_BUFFER_OVERRUN`: how every `__fastfail` ends a process
/// (Rust's `abort`, the C runtime's `abort`, a `/GS` cookie check).
#[cfg(windows)]
const STATUS_STACK_BUFFER_OVERRUN: u32 = 0xC000_0409;

/// `STATUS_HEAP_CORRUPTION`: the heap's own fail-fast.
#[cfg(windows)]
const STATUS_HEAP_CORRUPTION: u32 = 0xC000_0374;

/// The exception codes a dead worker's class names
/// (<https://learn.microsoft.com/windows/win32/debug/getexceptioncode>).
#[cfg(windows)]
const EXCEPTION_NAMES: &[(u32, &str)] = &[
    (0xC000_0005, "access-violation"),
    (0xC000_00FD, "stack-overflow"),
    (0xC000_001D, "illegal-instruction"),
    (0xC000_0006, "in-page-error"),
    (0xC000_0094, "integer-divide-by-zero"),
    (0xC000_0095, "integer-overflow"),
    (0xC000_0096, "privileged-instruction"),
    (0xC000_008C, "array-bounds-exceeded"),
    (0x8000_0002, "datatype-misalignment"),
];

/// Make this process leave no dump of its memory when it dies. Idempotent
/// and cheap; a worker calls it at start and before every job, the parent
/// once, before discovery opens any store. Nothing undoes it: memory freed
/// after a read still holds what was read.
pub(crate) fn keep_crashes_from_dumping() {
    #[cfg(unix)]
    {
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `setrlimit` reads the struct we pass and changes only this
        // process's limit. Failure leaves the default, which is no worse.
        unsafe {
            libc::setrlimit(libc::RLIMIT_CORE, &none);
        }
    }
    // A core-dump pipe handler is not bound by RLIMIT_CORE on every kernel;
    // a non-dumpable process is never dumped
    // (https://man7.org/linux/man-pages/man2/pr_set_dumpable.2const.html).
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_DUMPABLE takes plain integer arguments and affects only
    // this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
    #[cfg(windows)]
    windows::keep_wer_away();
}

/// End a worker whose panic hook has reported the panic, before the
/// `panic = "abort"` runtime fails fast (Windows). In builds that unwind,
/// the worker catches the panic and carries on, so this does nothing; on
/// Unix the abort's `SIGABRT` dumps no core (see the module docs) and is
/// left as it is.
pub(crate) fn end_panicked_worker() {
    #[cfg(all(windows, panic = "abort"))]
    windows::terminate_self(PANICKED_EXIT_CODE);
}

/// How a worker's Windows exit code describes its death, for the report's
/// `worker-exited:<class>`. Only integers go in, so nothing of a session can
/// come out.
#[cfg(windows)]
pub(crate) fn describe_windows_exit(code: u32) -> String {
    if code == PANICKED_EXIT_CODE {
        return "panicked".to_string();
    }
    if code & 0xFFFF_0000 == FAULT_EXIT_BASE {
        let low = code & 0xFFFF;
        // Only the low half survives the exit code; the names are distinct
        // in it.
        return match EXCEPTION_NAMES.iter().find(|(known, _)| known & 0xFFFF == low) {
            Some((_, name)) => format!("fault-{name}"),
            None => format!("fault-0x{low:04x}"),
        };
    }
    if code == STATUS_STACK_BUFFER_OVERRUN {
        return "fast-fail".to_string();
    }
    if code == STATUS_HEAP_CORRUPTION {
        return "heap-corruption".to_string();
    }
    // An unhandled exception that got past the filter: the job's
    // DIE_ON_UNHANDLED_EXCEPTION ended the process with its code.
    if let Some((_, name)) = EXCEPTION_NAMES.iter().find(|(known, _)| *known == code) {
        return format!("exception-{name}");
    }
    if code < 0x1_0000 {
        format!("code-{code}")
    } else {
        format!("code-0x{code:08x}")
    }
}

/// Put a just-started worker into a job object that keeps WER away from
/// its unhandled exceptions and kills it when the parent lets go of the job
/// (see the module docs). The worker has read no session yet: it gets its
/// first job only after this returns. `None` when the job cannot be made
/// (an old Windows refusing a nested job, say); the worker's own guards
/// still apply.
#[cfg(windows)]
pub(crate) fn contain_worker(
    child: &std::process::Child,
) -> Option<ah_sandbox_windows::job_object::JobObjectContainer> {
    use ah_sandbox_windows::job_object::{JobObjectConfig, JobObjectContainer};
    use std::os::windows::io::AsRawHandle as _;
    let config = JobObjectConfig {
        die_on_unhandled_exception: true,
        ..JobObjectConfig::default()
    };
    let job = JobObjectContainer::create("ah-session-audit-worker", &config).ok()?;
    // SAFETY: the handle belongs to `child`, which outlives this call.
    unsafe { job.assign_process(child.as_raw_handle()) }.ok()?;
    Some(job)
}

/// Test-only (fault injection): take this worker's own guards away, so
/// that a fault shows what the parent's job object alone does.
#[cfg(windows)]
pub(crate) fn drop_in_process_guards() {
    windows::drop_guards();
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
        SEM_NOOPENFILEERRORBOX, SetErrorMode, SetUnhandledExceptionFilter,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

    use super::FAULT_EXIT_BASE;

    /// `EXCEPTION_EXECUTE_HANDLER`, should `TerminateProcess` ever return.
    const EXCEPTION_EXECUTE_HANDLER: i32 = 1;

    /// The error mode the worker keeps.
    pub(super) const GUARDED_ERROR_MODE: u32 =
        SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX;

    pub(super) fn keep_wer_away() {
        // SAFETY: both calls take and return plain values and change only
        // this process's error handling. `end_on_unhandled_exception` is a
        // valid filter for the process's lifetime.
        unsafe {
            SetErrorMode(GetErrorMode() | GUARDED_ERROR_MODE);
            SetUnhandledExceptionFilter(Some(end_on_unhandled_exception));
        }
    }

    pub(super) fn drop_guards() {
        // SAFETY: as in `keep_wer_away`.
        unsafe {
            SetErrorMode(0);
            SetUnhandledExceptionFilter(None);
        }
    }

    pub(super) fn terminate_self(code: u32) {
        // SAFETY: the pseudo-handle of the current process is always valid;
        // terminating it is the point.
        unsafe {
            TerminateProcess(GetCurrentProcess(), code);
        }
    }

    /// The top-level exception filter: end the process at once with a code
    /// that names the exception, before `UnhandledExceptionFilter` can hand
    /// it to WER. It touches no lock and allocates nothing, since it runs
    /// in a thread that just faulted (on a stack that may have overflowed).
    unsafe extern "system" fn end_on_unhandled_exception(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes a valid `EXCEPTION_POINTERS`; both
        // pointers are checked for null all the same.
        let code = unsafe {
            info.as_ref()
                .and_then(|info| info.ExceptionRecord.as_ref())
                .map_or(0, |record| record.ExceptionCode as u32)
        };
        terminate_self(FAULT_EXIT_BASE | (code & 0xFFFF));
        EXCEPTION_EXECUTE_HANDLER
    }

    #[cfg(test)]
    pub(super) fn current_filter_is_ours() -> bool {
        // SAFETY: as in `keep_wer_away`; the filter read back is put back.
        unsafe {
            let current = SetUnhandledExceptionFilter(None);
            SetUnhandledExceptionFilter(current);
            current.is_some_and(|filter| {
                std::ptr::fn_addr_eq(
                    filter,
                    end_on_unhandled_exception
                        as unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32,
                )
            })
        }
    }

    #[cfg(test)]
    pub(super) fn error_mode() -> u32 {
        // SAFETY: reads this process's error mode.
        unsafe { GetErrorMode() }
    }
}

/// Test-only: whether [`keep_crashes_from_dumping`]'s guards are in place in
/// this process, read back from the operating system. Windows: the error
/// mode has every bit of the guarded mode and the exception filter is ours.
/// Unix: both core-size limits are 0, and on Linux the process is not
/// dumpable.
#[cfg(test)]
pub(crate) fn guards_in_place() -> bool {
    #[cfg(windows)]
    {
        windows::error_mode() & windows::GUARDED_ERROR_MODE == windows::GUARDED_ERROR_MODE
            && windows::current_filter_is_ours()
    }
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: libc::RLIM_INFINITY,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: `getrlimit` writes the struct we pass.
        let read = unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) } == 0;
        #[cfg(target_os = "linux")]
        // SAFETY: PR_GET_DUMPABLE takes no pointer and returns the flag.
        let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) } != 0;
        #[cfg(not(target_os = "linux"))]
        let dumpable = false;
        read && limit.rlim_cur == 0 && limit.rlim_max == 0 && !dumpable
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// The guards are in place after the call, and in place again after
    /// something took them away. Each test runs in its own process
    /// (nextest), so changing this process's error mode is contained.
    #[test]
    #[serial_test::parallel(env)]
    fn worker_guards_keep_windows_error_reporting_away() {
        keep_crashes_from_dumping();
        assert_eq!(
            windows::error_mode() & windows::GUARDED_ERROR_MODE,
            windows::GUARDED_ERROR_MODE
        );
        assert!(windows::current_filter_is_ours());
        drop_in_process_guards();
        assert_eq!(windows::error_mode() & windows::GUARDED_ERROR_MODE, 0);
        assert!(!windows::current_filter_is_ours());
        keep_crashes_from_dumping();
        assert_eq!(
            windows::error_mode() & windows::GUARDED_ERROR_MODE,
            windows::GUARDED_ERROR_MODE
        );
        assert!(windows::current_filter_is_ours());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_exit_codes_name_how_the_worker_died() {
        assert_eq!(describe_windows_exit(PANICKED_EXIT_CODE), "panicked");
        assert_eq!(describe_windows_exit(0xE0AE_0005), "fault-access-violation");
        assert_eq!(describe_windows_exit(0xE0AE_00FD), "fault-stack-overflow");
        assert_eq!(
            describe_windows_exit(0xE0AE_0002),
            "fault-datatype-misalignment"
        );
        assert_eq!(describe_windows_exit(0xE0AE_7363), "fault-0x7363");
        assert_eq!(describe_windows_exit(0xC000_0409), "fast-fail");
        assert_eq!(describe_windows_exit(0xC000_0374), "heap-corruption");
        assert_eq!(
            describe_windows_exit(0xC000_0005),
            "exception-access-violation"
        );
        assert_eq!(
            describe_windows_exit(0xC000_00FD),
            "exception-stack-overflow"
        );
        assert_eq!(describe_windows_exit(1), "code-1");
        assert_eq!(describe_windows_exit(0xC000_013A), "code-0xc000013a");
    }
}
