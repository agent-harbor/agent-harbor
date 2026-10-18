// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-level data: `proc_pidinfo(PROC_PIDTASKALLINFO)`,
//! `proc_pidinfo(PROC_PIDT_SHORTBSDINFO)` and `proc_pid_rusage`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::ffi;
use super::{c_chars_to_string, c_pid, errno, mach_ticks_to_ns, map_errno, pidinfo_struct};
use crate::error::InspectError;
use crate::types::ProcessState;

/// `pbi_status` / `pbsi_status` (`<sys/proc.h>` `p_stat`).
///
/// Note that `Running` (`SRUN`) is the status of nearly every live macOS
/// process, including one whose threads are all blocked: BSD `p_stat` only
/// distinguishes runnable from stopped, idle and zombie. Whether threads are
/// actually on a CPU comes from the thread run states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BsdStatus {
    /// `SIDL`: being created.
    Idle,
    /// `SRUN`: runnable.
    Running,
    /// `SSLEEP`: sleeping (rare on modern XNU).
    Sleeping,
    /// `SSTOP`: stopped by a job-control or debugger signal.
    Stopped,
    /// `SZOMB`: exited, not yet reaped.
    Zombie,
    /// A value this crate does not know.
    Unknown(u32),
}

impl BsdStatus {
    /// Decode `p_stat`.
    pub fn from_raw(raw: u32) -> Self {
        match raw {
            libc::SIDL => Self::Idle,
            libc::SRUN => Self::Running,
            libc::SSLEEP => Self::Sleeping,
            libc::SSTOP => Self::Stopped,
            libc::SZOMB => Self::Zombie,
            other => Self::Unknown(other),
        }
    }
}

/// `NODEV`: `e_tdev` of a process without a controlling terminal.
const NODEV: u32 = u32::MAX;

/// One `PROC_PIDTASKALLINFO` read: identity, terminal, CPU, memory and
/// activity counters. CPU times are converted to nanoseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    /// Process id.
    pub pid: u32,
    /// Parent process id.
    pub ppid: u32,
    /// Process group id.
    pub pgid: u32,
    /// BSD `p_stat`.
    pub status: BsdStatus,
    /// The process name (`pbi_name`, falling back to `pbi_comm`).
    pub name: String,
    /// Controlling terminal device (`e_tdev`), `None` when there is none.
    pub controlling_tty: Option<u32>,
    /// Foreground process group of the controlling terminal (`e_tpgid`).
    pub tty_foreground_pgid: Option<u32>,
    /// When the process started.
    pub start_time: SystemTime,
    /// Effective uid.
    pub uid: u32,
    /// Open file descriptor table size (`pbi_nfiles`).
    pub open_files: u32,
    /// Total user CPU time of all threads, live and exited, in nanoseconds.
    pub user_time_ns: u64,
    /// Total system CPU time, in nanoseconds.
    pub system_time_ns: u64,
    /// Resident set size in bytes.
    pub resident_bytes: u64,
    /// Virtual size in bytes.
    pub virtual_bytes: u64,
    /// BSD system calls made so far.
    pub syscalls_unix: u64,
    /// Mach traps made so far.
    pub syscalls_mach: u64,
    /// Context switches so far.
    pub context_switches: u64,
    /// Page faults so far.
    pub page_faults: u64,
    /// Live threads.
    pub thread_count: u32,
    /// Threads currently running.
    pub running_threads: u32,
}

impl TaskSnapshot {
    /// User plus system CPU time in nanoseconds.
    pub fn cpu_time_ns(&self) -> u64 {
        self.user_time_ns.saturating_add(self.system_time_ns)
    }

    /// BSD system calls plus Mach traps.
    pub fn total_syscalls(&self) -> u64 {
        self.syscalls_unix.saturating_add(self.syscalls_mach)
    }

    /// Whether the process has a controlling terminal and is in its
    /// foreground process group — i.e. a read from the terminal would not
    /// stop it with `SIGTTIN`.
    pub fn is_terminal_foreground(&self) -> bool {
        self.controlling_tty.is_some() && self.tty_foreground_pgid == Some(self.pgid)
    }

    /// The generic process state this snapshot implies (see [`BsdStatus`]
    /// for why `SRUN` alone is not "running").
    pub fn process_state(&self) -> ProcessState {
        match self.status {
            BsdStatus::Stopped => ProcessState::Stopped,
            BsdStatus::Zombie => ProcessState::Zombie,
            BsdStatus::Idle | BsdStatus::Running | BsdStatus::Sleeping => {
                if self.running_threads > 0 {
                    ProcessState::Running
                } else {
                    ProcessState::Sleeping
                }
            }
            BsdStatus::Unknown(_) => ProcessState::Unknown,
        }
    }
}

/// Counter fields are `int32_t` in the kernel structure; they are counts
/// that wrap, so they are reinterpreted as unsigned rather than clamped.
fn counter(value: i32) -> u64 {
    u64::from(value as u32)
}

/// The start time the kernel recorded, or the epoch for a value too large
/// to represent (it comes from the kernel, but must not be able to panic).
fn start_time(secs: u64, usecs: u64) -> SystemTime {
    Duration::from_secs(secs)
        .checked_add(Duration::from_micros(usecs))
        .and_then(|since| UNIX_EPOCH.checked_add(since))
        .unwrap_or(UNIX_EPOCH)
}

/// Read `pid`'s [`TaskSnapshot`].
///
/// # Errors
///
/// [`InspectError::PermissionDenied`] for another user's process (use
/// [`short_info`]), [`InspectError::ProcessNotFound`] /
/// [`InspectError::ProcessExited`] when it is gone or a zombie.
pub fn task_snapshot(pid: u32) -> Result<TaskSnapshot, InspectError> {
    // SAFETY: `proc_taskallinfo` is plain data; PROC_PIDTASKALLINFO fills it.
    let info: libc::proc_taskallinfo =
        unsafe { pidinfo_struct(pid, libc::PROC_PIDTASKALLINFO, 0, "PROC_PIDTASKALLINFO") }?;
    let bsd = &info.pbsd;
    let task = &info.ptinfo;
    let name = {
        let long = c_chars_to_string(&bsd.pbi_name);
        if long.is_empty() {
            c_chars_to_string(&bsd.pbi_comm)
        } else {
            long
        }
    };
    let controlling_tty = (bsd.e_tdev != NODEV).then_some(bsd.e_tdev);
    Ok(TaskSnapshot {
        pid: bsd.pbi_pid,
        ppid: bsd.pbi_ppid,
        pgid: bsd.pbi_pgid,
        status: BsdStatus::from_raw(bsd.pbi_status),
        name,
        controlling_tty,
        tty_foreground_pgid: controlling_tty.and((bsd.e_tpgid != 0).then_some(bsd.e_tpgid)),
        start_time: start_time(bsd.pbi_start_tvsec, bsd.pbi_start_tvusec),
        uid: bsd.pbi_uid,
        open_files: bsd.pbi_nfiles,
        user_time_ns: mach_ticks_to_ns(task.pti_total_user),
        system_time_ns: mach_ticks_to_ns(task.pti_total_system),
        resident_bytes: task.pti_resident_size,
        virtual_bytes: task.pti_virtual_size,
        syscalls_unix: counter(task.pti_syscalls_unix),
        syscalls_mach: counter(task.pti_syscalls_mach),
        context_switches: counter(task.pti_csw),
        page_faults: counter(task.pti_faults),
        thread_count: u32::try_from(task.pti_threadnum).unwrap_or(0),
        running_threads: u32::try_from(task.pti_numrunning).unwrap_or(0),
    })
}

/// When `pid`'s process started (`proc_pidinfo(PROC_PIDTBSDINFO)`
/// `pbi_start_tvsec`/`pbi_start_tvusec`, microsecond resolution) — the
/// identity that tells two processes that held the same pid apart.
///
/// # Errors
///
/// As [`task_snapshot`].
pub fn start_time_of(pid: u32) -> Result<SystemTime, InspectError> {
    // SAFETY: `proc_bsdinfo` is plain data; PROC_PIDTBSDINFO fills it.
    let info: libc::proc_bsdinfo =
        unsafe { pidinfo_struct(pid, libc::PROC_PIDTBSDINFO, 0, "PROC_PIDTBSDINFO") }?;
    Ok(start_time(info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// Confirm that `pid` still names the process that started at `started`.
///
/// libproc is read one call at a time, and nothing stops the process from
/// exiting — and the kernel from handing its pid to a new process — between
/// two calls. A reading assembled from several calls (a task record, then its
/// threads, then its descriptors; or two snapshots a level apart) is only
/// about one process if the pid's start time is the same at the end as it was
/// at the start. A different start time means the process that was being read
/// exited during the reading: [`InspectError::ProcessExited`], so callers
/// abort the reading exactly as they do for a process that is simply gone.
///
/// # Errors
///
/// [`InspectError::ProcessExited`] when the pid now names another process;
/// otherwise as [`start_time_of`].
pub fn ensure_same_process(pid: u32, started: SystemTime) -> Result<(), InspectError> {
    if start_time_of(pid)? == started {
        Ok(())
    } else {
        Err(InspectError::ProcessExited(pid))
    }
}

/// The fields of `PROC_PIDT_SHORTBSDINFO`: readable for **any** user's
/// process, so it is what a caller degrades to when [`task_snapshot`] is
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortBsdInfo {
    /// Process id.
    pub pid: u32,
    /// Parent process id.
    pub ppid: u32,
    /// Process group id.
    pub pgid: u32,
    /// BSD `p_stat`.
    pub status: BsdStatus,
    /// The (16-character) command name.
    pub name: String,
    /// Effective uid.
    pub uid: u32,
}

/// Read `pid`'s [`ShortBsdInfo`].
///
/// # Errors
///
/// [`InspectError::ProcessNotFound`] / [`InspectError::ProcessExited`] when
/// it is gone or a zombie.
pub fn short_info(pid: u32) -> Result<ShortBsdInfo, InspectError> {
    // SAFETY: `proc_bsdshortinfo` is plain data; the flavour fills it.
    let info: ffi::proc_bsdshortinfo = unsafe {
        pidinfo_struct(
            pid,
            ffi::PROC_PIDT_SHORTBSDINFO,
            0,
            "PROC_PIDT_SHORTBSDINFO",
        )
    }?;
    Ok(ShortBsdInfo {
        pid: info.pbsi_pid,
        ppid: info.pbsi_ppid,
        pgid: info.pbsi_pgid,
        status: BsdStatus::from_raw(info.pbsi_status),
        name: c_chars_to_string(&info.pbsi_comm),
        uid: info.pbsi_uid,
    })
}

/// Cumulative resource usage (`proc_pid_rusage(RUSAGE_INFO_V4)`), the
/// progress signals libproc offers beyond CPU: disk and logical I/O.
///
/// macOS has no public per-process network byte counter (`nettop` uses the
/// private NetworkStatistics framework), so network progress is not part of
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResourceUsage {
    /// User CPU time in nanoseconds.
    pub user_time_ns: u64,
    /// System CPU time in nanoseconds.
    pub system_time_ns: u64,
    /// Bytes read from disk.
    pub disk_bytes_read: u64,
    /// Bytes written to disk.
    pub disk_bytes_written: u64,
    /// Bytes written through the file system, including writes still in the
    /// buffer cache (`ri_logical_writes`) — the earliest sign of file output.
    pub logical_bytes_written: u64,
    /// Instructions retired (Apple Silicon; 0 where unsupported).
    pub instructions: u64,
}

impl ResourceUsage {
    /// The I/O progress signal: bytes read from disk plus bytes logically
    /// written (which already include what reaches the disk).
    pub fn io_bytes(&self) -> u64 {
        self.disk_bytes_read.saturating_add(self.logical_bytes_written)
    }
}

/// Read `pid`'s [`ResourceUsage`].
///
/// # Errors
///
/// As [`task_snapshot`].
pub fn resource_usage(pid: u32) -> Result<ResourceUsage, InspectError> {
    let cpid = c_pid(pid)?;
    // SAFETY: plain data, all-zero valid.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid `rusage_info_v4` out-buffer; the flavour
    // selects exactly that structure.
    let rc = unsafe {
        libc::proc_pid_rusage(
            cpid,
            libc::RUSAGE_INFO_V4,
            (&mut info as *mut libc::rusage_info_v4).cast(),
        )
    };
    if rc != 0 {
        return Err(map_errno(pid, errno(), "proc_pid_rusage(RUSAGE_INFO_V4)"));
    }
    Ok(ResourceUsage {
        user_time_ns: mach_ticks_to_ns(info.ri_user_time),
        system_time_ns: mach_ticks_to_ns(info.ri_system_time),
        disk_bytes_read: info.ri_diskio_bytesread,
        disk_bytes_written: info.ri_diskio_byteswritten,
        logical_bytes_written: info.ri_logical_writes,
        instructions: info.ri_instructions,
    })
}
