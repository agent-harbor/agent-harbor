// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Finding the processes that carry a marker in their environment.
//!
//! Every process of this user is listed and its environment read:
//!
//! * macOS: `proc_listallpids`, then `sysctl(CTL_KERN, KERN_PROCARGS2, pid)`,
//!   which returns `argc`, the executable path, the argument vector and the
//!   environment the process was started with (see XNU's
//!   `bsd/kern/kern_sysctl.c`, `sysctl_procargsx`). XNU answers it for a
//!   process of the caller's own uid only, which is every process a test
//!   starts (`ps -E` reads the same data).
//! * Linux: `/proc`, then `/proc/<pid>/environ` (`proc(5)`), readable for a
//!   process of the caller's own uid.
//!
//! A process whose environment cannot be read is not marked: this module
//! only ever *narrows* what may be signalled.
//!
//! The marker is matched as one complete `NAME=` prefix of a NUL-terminated
//! string anywhere in that data, rather than by locating where the argument
//! vector ends: an empty argument is indistinguishable from the padding that
//! precedes the arguments in `KERN_PROCARGS2`, so a positional parse can take
//! the first environment string for an argument. The marker names are unique
//! per tree and never appear as an argument of anything the tests start.

use std::fmt;

use ah_proc_contain::walk;

/// A live (not zombie) process that carries a tree's marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkedProcess {
    /// Its process ID.
    pub pid: i32,
    /// Its parent's process ID when it was listed.
    pub ppid: i32,
    /// Its process group when it was listed (`-1` if it could not be read).
    pub pgid: i32,
    /// Its start time: with the PID, its identity (see
    /// [`ah_proc_contain::walk::start_time`]).
    pub start: u64,
    /// Its command line, for diagnostics.
    pub command: String,
}

impl MarkedProcess {
    /// Whether the process has exited: it is gone, a zombie, or its PID names
    /// another process now.
    #[must_use]
    pub fn has_exited(&self) -> bool {
        walk::read_stat(self.pid).is_none_or(|stat| stat.zombie || stat.start != self.start)
    }

    /// Whether `pid` still names this process (and it has not exited).
    pub(crate) fn is_current(&self) -> bool {
        walk::read_stat(self.pid).is_some_and(|stat| !stat.zombie && stat.start == self.start)
    }
}

impl fmt::Display for MarkedProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "pid {} (ppid {}, pgid {}): {}",
            self.pid, self.ppid, self.pgid, self.command
        )
    }
}

/// Longest command line kept for diagnostics.
const MAX_COMMAND_CHARS: usize = 240;

/// Every live process of this user, other than the caller, whose environment
/// holds `marker` (as `marker=…`).
#[must_use]
pub fn marked_processes(marker: &str) -> Vec<MarkedProcess> {
    let needle = format!("{marker}=").into_bytes();
    let me = i32::try_from(std::process::id()).unwrap_or(i32::MAX);
    let mut data = Vec::new();
    let mut marked = Vec::new();
    let carries_marker = |pid: i32, data: &mut Vec<u8>| -> bool {
        read_process_data(pid, data)
            && strings(environment_data(data)).any(|string| string.starts_with(&needle))
    };
    for pid in all_pids() {
        // First the cheap filter: another user's process fails the read
        // outright (and its state would be read the slow way, see
        // `walk::probe`).
        if pid <= 1 || pid == me || !carries_marker(pid, &mut data) {
            continue;
        }
        // Then the identity: the start time is read on both sides of a second
        // read of the environment, so that read is known to belong to the
        // process identified.
        let Some(before) = walk::read_stat(pid) else {
            continue;
        };
        if before.zombie || !carries_marker(pid, &mut data) {
            continue;
        }
        let Some(after) = walk::read_stat(pid) else {
            continue;
        };
        if after.zombie || after.start != before.start {
            continue;
        }
        // SAFETY: plain syscall.
        let pgid = unsafe { libc::getpgid(pid) };
        marked.push(MarkedProcess {
            pid,
            ppid: after.ppid,
            pgid,
            start: after.start,
            command: command_line(pid, &data),
        });
    }
    marked
}

/// The NUL-terminated strings of `data`, empty ones skipped.
fn strings(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|byte| *byte == 0).filter(|string| !string.is_empty())
}

fn shorten(mut command: String) -> String {
    if let Some((index, _)) = command.char_indices().nth(MAX_COMMAND_CHARS) {
        command.truncate(index);
        command.push('…');
    }
    command
}

/// Every PID in the process table (macOS: `proc_listallpids`, retried with
/// a larger buffer while the buffer comes back full).
#[cfg(target_os = "macos")]
fn all_pids() -> Vec<i32> {
    let mut pids: Vec<libc::c_int> = vec![0; 4096];
    loop {
        let bytes =
            libc::c_int::try_from(pids.len().saturating_mul(std::mem::size_of::<libc::c_int>()))
                .unwrap_or(libc::c_int::MAX);
        // SAFETY: the buffer is valid for `bytes` bytes.
        let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        let Ok(count) = usize::try_from(listed) else {
            return Vec::new();
        };
        if count < pids.len() || pids.len() >= 1 << 20 {
            pids.truncate(count.min(pids.len()));
            return pids;
        }
        let grown = pids.len().saturating_mul(2);
        pids.resize(grown, 0);
    }
}

/// Every PID in the process table (Linux: the numeric entries of `/proc`).
#[cfg(not(target_os = "macos"))]
fn all_pids() -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .collect()
}

/// Read `pid`'s `KERN_PROCARGS2` data into `data` (see the module docs).
#[cfg(target_os = "macos")]
fn read_process_data(pid: i32, data: &mut Vec<u8>) -> bool {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: a size query: no buffer is passed, so nothing is written but
    // `size`.
    let queried = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if queried != 0 || size == 0 {
        return false;
    }
    data.clear();
    data.resize(size, 0);
    // SAFETY: `data` is valid for `size` bytes, which the kernel never
    // exceeds and updates to what it wrote.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            data.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return false;
    }
    data.truncate(size);
    true
}

/// Read `pid`'s `/proc/<pid>/environ` into `data`.
#[cfg(not(target_os = "macos"))]
fn read_process_data(pid: i32, data: &mut Vec<u8>) -> bool {
    match std::fs::read(format!("/proc/{pid}/environ")) {
        Ok(environ) => {
            *data = environ;
            true
        }
        Err(_) => false,
    }
}

/// The part of the data [`read_process_data`] read that the marker is looked
/// for in: everything past `argc` (macOS), the whole environment (Linux).
#[cfg(target_os = "macos")]
fn environment_data(data: &[u8]) -> &[u8] {
    data.get(std::mem::size_of::<libc::c_int>()..).unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
fn environment_data(data: &[u8]) -> &[u8] {
    data
}

/// `pid`'s command line, from its `KERN_PROCARGS2` data (macOS: the
/// executable path is followed by `argc` arguments; an empty argument is
/// lost, which only affects this diagnostic).
#[cfg(target_os = "macos")]
fn command_line(_pid: i32, data: &[u8]) -> String {
    let argc = data
        .get(..std::mem::size_of::<libc::c_int>())
        .and_then(|bytes| bytes.try_into().ok())
        .map(libc::c_int::from_ne_bytes)
        .and_then(|argc| usize::try_from(argc).ok())
        .unwrap_or(0);
    let words: Vec<String> = strings(environment_data(data))
        .skip(1)
        .take(argc)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect();
    shorten(words.join(" "))
}

/// `pid`'s command line (Linux: `/proc/<pid>/cmdline`).
#[cfg(not(target_os = "macos"))]
fn command_line(pid: i32, _data: &[u8]) -> String {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let words: Vec<String> = strings(&cmdline)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect();
    shorten(words.join(" "))
}
