// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Busy calls per **thread** ([`crate::progress::busy`]): each thread's CPU
//! from `/proc/<pid>/task/<tid>/stat` (`utime` + `stime`) and its read- and
//! write-family system calls from `/proc/<pid>/task/<tid>/io` (`syscr` +
//! `syscw`, proc(5)), judged thread by thread.
//!
//! `syscr` and `syscw` count every `read`, `write` and their vectored and
//! positioned forms, whether or not the call blocked, so a process that
//! computes and writes to a pipe its reader keeps drained counts as busy
//! although it never sleeps. A loop spinning on its own code makes none; one
//! spinning on a read or write that fails at once (`EAGAIN`) counts, and
//! cannot be told from work here. Calls outside the read
//! and write families (`poll`, `futex`, `nanosleep`, `send`/`recv` on a
//! socket) are not counted: a runtime's timer thread, which wakes up on
//! those, adds nothing, and is judged apart from its spinning neighbour
//! anyway. `/proc/<pid>/syscall`, the other system-call reading
//! (`syscall.rs`), cannot serve here: it names a call only while the process
//! sleeps in it, so a process whose calls never block reads `running` at
//! every sample, as a busy loop does.
//!
//! Reading a thread's `io` file takes the same access as the process's
//! (`io.rs`): a thread that cannot be read is left out, never guessed. A
//! process none of whose threads can be read (one that made itself
//! non-dumpable, which hides its `io` files from everyone without
//! `CAP_SYS_PTRACE`) gives `None`, "cannot judge", never a count of 0.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::sync::Mutex;
use std::time::Instant;

use super::cpu::CpuSampler;
use crate::progress::busy::{BusyCalls, UnitReading};

/// Past this many tracked processes, a sample drops those that are gone.
/// The sampler of a long-lived monitor samples every process of every
/// command it diagnoses, and nothing else tells it a process ended.
const PRUNE_ABOVE: usize = 1024;

/// Samples the busy calls of processes, judged per thread. See the module
/// documentation.
#[derive(Debug)]
pub struct BusyThreadSampler {
    cpu: CpuSampler,
    tracked: Mutex<HashMap<u32, BusyCalls>>,
}

impl BusyThreadSampler {
    /// A sampler that has seen no process yet.
    pub fn new() -> Self {
        Self {
            cpu: CpuSampler::new(),
            tracked: Mutex::new(HashMap::new()),
        }
    }

    /// The busy calls of `pid` so far: the read and write calls its threads
    /// made over intervals in which the same thread used at least
    /// [`crate::progress::busy::BUSY_CPU_SHARE`] of a core.
    ///
    /// `None` when no thread of `pid` can be read (the process is gone, or
    /// its `io` files are refused); never an error, as the count is
    /// advisory.
    pub fn sample(&self, pid: u32) -> Option<u64> {
        let readings = self.read_threads(pid)?;
        let at = Instant::now();
        let mut tracked = match self.tracked.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if tracked.len() > PRUNE_ABOVE {
            tracked.retain(|&known, _| known == pid || process_exists(known));
        }
        Some(tracked.entry(pid).or_default().advance(at, &readings, 0))
    }

    /// Each readable thread's CPU and read/write calls, or `None` when none
    /// can be read.
    fn read_threads(&self, pid: u32) -> Option<HashMap<u32, UnitReading>> {
        let entries = fs::read_dir(format!("/proc/{pid}/task")).ok()?;
        let mut readings = HashMap::new();
        for entry in entries.flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            // A thread that exits between the listing and the reads, or
            // whose files are refused, is left out.
            let Some(cpu_us) = fs::read_to_string(entry.path().join("stat"))
                .ok()
                .and_then(|stat| self.cpu.parse_stat_for_cpu(&stat, tid).ok())
                .map(|cpu| cpu.total_us)
            else {
                continue;
            };
            let Some(calls) = fs::read_to_string(entry.path().join("io"))
                .ok()
                .and_then(|io| parse_read_write_calls(&io))
            else {
                continue;
            };
            readings.insert(tid, UnitReading { cpu_us, calls });
        }
        (!readings.is_empty()).then_some(readings)
    }
}

impl Default for BusyThreadSampler {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `/proc/<pid>` exists.
fn process_exists(pid: u32) -> bool {
    fs::metadata(format!("/proc/{pid}")).is_ok()
}

/// `syscr` + `syscw` of an `io` file, or `None` unless both are there.
fn parse_read_write_calls(io: &str) -> Option<u64> {
    let field = |name: &str| {
        io.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.trim().parse::<u64>().ok())
    };
    Some(field("syscr:")?.saturating_add(field("syscw:")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_syscr_and_syscw() {
        let io = "rchar: 100\nwchar: 200\nsyscr: 7\nsyscw: 5\nread_bytes: 0\nwrite_bytes: 0\n\
                  cancelled_write_bytes: 0\n";
        assert_eq!(parse_read_write_calls(io), Some(12));
        assert_eq!(parse_read_write_calls("syscr: 7\n"), None);
        assert_eq!(parse_read_write_calls("syscr: x\nsyscw: 1\n"), None);
    }

    /// `script` under `sh`, given 100 ms to reach its loop.
    fn spawn_sh(script: &str) -> std::process::Child {
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn sh");
        std::thread::sleep(Duration::from_millis(100));
        child
    }

    /// The busy calls of `child` since `first`, as `sampler` reads them now.
    fn busy_since(sampler: &BusyThreadSampler, child: &std::process::Child, first: u64) -> u64 {
        let now = sampler.sample(child.id());
        now.unwrap_or_else(|| panic!("the shell's threads are readable"))
            .saturating_sub(first)
    }

    /// A single-threaded process that computes and writes, and never blocks
    /// (its output is `/dev/null`), is busy. It is sampled every 300 ms
    /// until it shows, for up to 10 s, so that a loaded host that leaves it
    /// little CPU in one interval does not fail the test.
    #[test]
    fn a_process_computing_and_writing_without_blocking_is_busy() {
        let mut child = spawn_sh("exec yes > /dev/null");
        let sampler = BusyThreadSampler::new();
        let first = sampler.sample(child.id()).expect("the shell's threads are readable");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut calls = 0;
        while calls == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            calls = busy_since(&sampler, &child, first);
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(calls > 0, "yes writes all the time");
    }

    /// A shell spinning on a builtin uses a core and makes no read or write
    /// call: not busy over three judged intervals (the negative control of
    /// the test above).
    #[test]
    fn a_spinning_shell_is_not_busy() {
        let mut child = spawn_sh("while :; do :; done");
        let sampler = BusyThreadSampler::new();
        let first = sampler.sample(child.id()).expect("the shell's threads are readable");
        let mut calls = 0;
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(300));
            calls = busy_since(&sampler, &child, first);
        }
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(calls, 0);
    }

    #[test]
    fn a_missing_process_is_none() {
        assert_eq!(BusyThreadSampler::new().sample(u32::MAX - 1), None);
    }
}
