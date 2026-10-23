// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Safe wrappers over `libproc` (`proc_pidinfo`, `proc_pidfdinfo`,
//! `proc_listchildpids`, `proc_pid_rusage`) and `sysctl(KERN_PROCARGS2)`.
//!
//! These are the macOS inspection primitives `specs/Agent-Anti-Halting.md`
//! § "macOS Degraded Mode" names for L0/L1 and § "macOS: libproc FD
//! Enumeration" names for L3. None requires the debugger entitlement or
//! `task_for_pid`; XNU only requires the caller to share the target's
//! effective uid (or be root). What the kernel refuses is reported as
//! [`InspectError::PermissionDenied`], so a caller can degrade instead of
//! failing (`PROC_PIDT_SHORTBSDINFO`, which has no uid check, backs the
//! process-info fallback).
//!
//! # Units
//!
//! `proc_taskinfo::pti_total_user` / `pti_total_system` and the
//! `rusage_info_v4` CPU times are in **Mach absolute time units**, not
//! nanoseconds: on Apple Silicon one unit is 125/3 ns. They are converted
//! with the kernel's timebase frequency, `sysctl hw.tbfrequency`
//! ([`mach_ticks_to_ns`]) — not with `mach_timebase_info`, which an x86_64
//! build running under Rosetta sees as 1/1 although the kernel still counts
//! these fields in 24 MHz ticks. `proc_threadinfo` times are already
//! nanoseconds.
//!
//! # `errno`
//!
//! The libproc calls return 0 both on failure and for an empty result, and
//! do not reset `errno` on success. Every call is preceded by
//! [`clear_errno`], so a 0 with `errno` still 0 is an empty result rather
//! than a stale error from an unrelated earlier call.
//!
//! # References
//!
//! - `<sys/proc_info.h>` / `<libproc.h>`:
//!   <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h>
//! - XNU's implementation: <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/proc_info.c>
//! - `mach_timebase_info`: <https://developer.apple.com/documentation/kernel/1462446-mach_timebase_info>
//! - Apple Developer Forums on `proc_pidfdinfo` socket inspection:
//!   <https://developer.apple.com/forums/thread/728731>

pub mod fd_info;
pub mod ffi;
pub mod procargs;
pub mod socket_info;
pub mod task_info;
pub mod thread_info;

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::error::InspectError;

pub use fd_info::{MacFdEntry, MacFdKind, VnodeType, list_fds};
pub use procargs::{process_args, process_env_var};
pub use socket_info::MacSocketInfo;
pub use task_info::{
    BsdStatus, ResourceUsage, ShortBsdInfo, TaskSnapshot, ensure_same_process, resource_usage,
    short_info, start_time_of, task_snapshot,
};
pub use thread_info::{MacThreadInfo, ThreadRunState, list_threads};

/// The calling thread's `errno`.
pub(crate) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Reset the calling thread's `errno` before a libproc call (see the
/// module documentation).
pub(crate) fn clear_errno() {
    // SAFETY: `__error` returns the calling thread's `errno` location, which
    // is valid for the thread's lifetime.
    unsafe {
        *libc::__error() = 0;
    }
}

/// Map a failed `proc_pidinfo`-family call's `errno` to an [`InspectError`].
///
/// XNU answers `ESRCH` both for a pid that does not exist and for a zombie
/// (which `proc_find` does not return); [`process_exists`] tells the two
/// apart, so a zombie is reported as [`InspectError::ProcessExited`] rather
/// than as not found.
pub(crate) fn map_errno(pid: u32, errno: i32, what: &str) -> InspectError {
    match errno {
        libc::ESRCH => {
            if process_exists(pid) {
                InspectError::ProcessExited(pid)
            } else {
                InspectError::ProcessNotFound(pid)
            }
        }
        // The call failed without saying why (libproc reports some failures
        // as an empty result): a vanished process explains it; otherwise
        // there is nothing better to say than that nothing came back.
        0 if !process_exists(pid) => InspectError::ProcessNotFound(pid),
        0 => InspectError::IoError(format!("{what} for pid {pid} returned nothing")),
        libc::EPERM | libc::EACCES => InspectError::PermissionDenied(format!(
            "{what} for pid {pid}: the kernel only describes processes of the caller's \
             effective uid (errno {errno})"
        )),
        _ => InspectError::IoError(format!(
            "{what} for pid {pid} failed: {}",
            std::io::Error::from_raw_os_error(errno)
        )),
    }
}

/// Convert a pid to the `c_int` the C API takes, rejecting values that do
/// not fit (and 0, which is the kernel task).
pub(crate) fn c_pid(pid: u32) -> Result<libc::c_int, InspectError> {
    match libc::c_int::try_from(pid) {
        Ok(value) if value > 0 => Ok(value),
        _ => Err(InspectError::InvalidPid(pid)),
    }
}

/// Whether `pid` names a process that exists (live or zombie), as `kill(pid,
/// 0)` reports it: success or `EPERM` means it exists.
pub fn process_exists(pid: u32) -> bool {
    let Ok(cpid) = c_pid(pid) else {
        return false;
    };
    // SAFETY: signal 0 performs only the existence and permission checks.
    let rc = unsafe { libc::kill(cpid, 0) };
    rc == 0 || errno() == libc::EPERM
}

/// The kernel's Mach absolute-time frequency (`sysctl hw.tbfrequency`):
/// 24 MHz on Apple Silicon — natively and under Rosetta — and 1 GHz on Intel.
fn timebase_frequency() -> Option<u64> {
    let mut frequency: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    // SAFETY: the name is NUL-terminated; `frequency` is valid for `size`
    // bytes, which the kernel updates to what it wrote.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.tbfrequency".as_ptr(),
            (&mut frequency as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && size == std::mem::size_of::<u64>() && frequency > 0).then_some(frequency)
}

/// The `(numer, denom)` converting Mach absolute time units to nanoseconds,
/// read once: `1e9 / hw.tbfrequency`, else `mach_timebase_info`.
fn timebase() -> (u64, u64) {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        if let Some(frequency) = timebase_frequency() {
            return (1_000_000_000, frequency);
        }
        let mut info = ffi::mach_timebase_info::default();
        // SAFETY: `info` is a valid out-pointer for the call's duration.
        let rc = unsafe { ffi::mach_timebase_info(&mut info) };
        if rc != 0 || info.numer == 0 || info.denom == 0 {
            // Intel Macs report 1/1; it is also the only safe guess when
            // both reads fail.
            (1, 1)
        } else {
            (u64::from(info.numer), u64::from(info.denom))
        }
    })
}

/// Convert a Mach absolute time interval to nanoseconds.
pub fn mach_ticks_to_ns(ticks: u64) -> u64 {
    let (numer, denom) = timebase();
    // u128 so the multiplication cannot overflow before the division.
    let ns = u128::from(ticks) * u128::from(numer) / u128::from(denom);
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// The pids of `pid`'s children (`proc_listchildpids`), zombies included.
///
/// # Errors
///
/// [`InspectError::InvalidPid`] for a pid the C API cannot take. libproc
/// reports a failed listing as no children, so a missing parent yields an
/// empty list.
pub fn child_pids(pid: u32) -> Result<Vec<u32>, InspectError> {
    let cpid = c_pid(pid)?;
    // `proc_listchildpids` fills at most the buffer it is given and returns
    // the number of pids written; a full buffer may mean truncation, so it is
    // retried with a larger one (bounded: a process with more than 64Ki live
    // children is reported truncated rather than grown without limit).
    let mut capacity = 64usize;
    loop {
        let mut pids = vec![0 as libc::c_int; capacity];
        let bytes = libc::c_int::try_from(capacity * std::mem::size_of::<libc::c_int>())
            .map_err(|_| InspectError::IoError("child pid buffer too large".to_string()))?;
        clear_errno();
        // SAFETY: the buffer is valid for `bytes` bytes.
        let count = unsafe { libc::proc_listchildpids(cpid, pids.as_mut_ptr().cast(), bytes) };
        if count < 0 {
            return Err(map_errno(pid, errno(), "proc_listchildpids"));
        }
        let count = usize::try_from(count).unwrap_or(0).min(capacity);
        if count < capacity || capacity >= 65_536 {
            return Ok(pids
                .into_iter()
                .take(count)
                .filter_map(|child| u32::try_from(child).ok())
                .filter(|&child| child != 0)
                .collect());
        }
        capacity *= 4;
    }
}

/// The executable path of `pid` (`proc_pidpath`).
///
/// # Errors
///
/// As [`map_errno`].
pub fn executable_path(pid: u32) -> Result<PathBuf, InspectError> {
    let cpid = c_pid(pid)?;
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
    clear_errno();
    // SAFETY: the buffer is valid for `size` bytes.
    let written = unsafe { libc::proc_pidpath(cpid, buffer.as_mut_ptr().cast(), size) };
    if written <= 0 {
        return Err(map_errno(pid, errno(), "proc_pidpath"));
    }
    buffer.truncate(usize::try_from(written).unwrap_or(0));
    Ok(PathBuf::from(String::from_utf8_lossy(&buffer).into_owned()))
}

/// Decode a fixed-size, NUL-padded C character array.
pub(crate) fn c_chars_to_string(chars: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `proc_pidinfo` into a zeroed `T`, checking that the kernel wrote exactly
/// one `T`.
///
/// # Safety
///
/// `T` must be a plain-data `#[repr(C)]` type for which all-zero bytes are a
/// valid value and whose size is the one the flavour fills.
pub(crate) unsafe fn pidinfo_struct<T: Copy>(
    pid: u32,
    flavor: libc::c_int,
    arg: u64,
    what: &str,
) -> Result<T, InspectError> {
    let cpid = c_pid(pid)?;
    // SAFETY: the caller guarantees all-zero is a valid `T`.
    let mut value: T = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<T>())
        .map_err(|_| InspectError::IoError(format!("{what}: result type too large")))?;
    clear_errno();
    // SAFETY: `value` is valid for `size` bytes.
    let written =
        unsafe { libc::proc_pidinfo(cpid, flavor, arg, (&mut value as *mut T).cast(), size) };
    if written <= 0 {
        return Err(map_errno(pid, errno(), what));
    }
    if written != size {
        return Err(InspectError::ParseError(format!(
            "{what} for pid {pid} returned {written} bytes, expected {size}"
        )));
    }
    Ok(value)
}

/// `proc_pidfdinfo` into a zeroed `T`.
///
/// # Safety
///
/// As [`pidinfo_struct`].
pub(crate) unsafe fn pidfdinfo_struct<T: Copy>(
    pid: u32,
    fd: i32,
    flavor: libc::c_int,
    what: &str,
) -> Result<T, InspectError> {
    let cpid = c_pid(pid)?;
    // SAFETY: the caller guarantees all-zero is a valid `T`.
    let mut value: T = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<T>())
        .map_err(|_| InspectError::IoError(format!("{what}: result type too large")))?;
    clear_errno();
    // SAFETY: `value` is valid for `size` bytes.
    let written =
        unsafe { libc::proc_pidfdinfo(cpid, fd, flavor, (&mut value as *mut T).cast(), size) };
    if written <= 0 {
        return Err(map_errno(pid, errno(), what));
    }
    if written != size {
        return Err(InspectError::ParseError(format!(
            "{what} for pid {pid} fd {fd} returned {written} bytes, expected {size}"
        )));
    }
    Ok(value)
}
