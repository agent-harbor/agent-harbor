// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`MacosProcessInspector`]: the [`ProcessInspector`] implementation for
//! macOS, over the [`super::libproc`] wrappers.
//!
//! # Degradation without entitlements
//!
//! Nothing here calls `task_for_pid`, so no debugger entitlement is needed.
//! What XNU refuses to a caller of another effective uid is degraded rather
//! than failed: [`ProcessInspector::get_process_info`] falls back to
//! `PROC_PIDT_SHORTBSDINFO` (pid, parent, status and name, readable for any
//! user) and leaves the fields it cannot read at their defaults, and
//! [`ProcessInspector::get_process_tree`] skips children it cannot describe.

use std::collections::{HashSet, VecDeque};

use super::libproc;
use crate::error::InspectError;
use crate::traits::ProcessInspector;
use crate::types::{FdInfo, ProcessInfo, ProcessState, ThreadInfo};

/// The most processes [`ProcessInspector::get_process_tree`] returns. A
/// command's tree is normally a handful of processes; the bound keeps a
/// fork bomb from turning one diagnosis into an unbounded walk.
pub const MAX_TREE_PROCESSES: usize = 4096;

/// The most descriptors [`ProcessInspector::enumerate_fds`] describes
/// (`MAX_FDS_TO_INSPECT`, `specs/Agent-Anti-Halting.md` § "macOS: libproc FD
/// Enumeration").
pub const MAX_FDS_TO_INSPECT: usize = 500;

/// macOS process inspector over libproc. Stateless, `Send + Sync`.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosProcessInspector;

impl MacosProcessInspector {
    /// A new inspector.
    pub fn new() -> Self {
        Self
    }

    /// The process's CPU usage in percent of one CPU, from the scheduler's
    /// decayed per-thread usage (so a single read is meaningful — unlike
    /// Linux, where a percentage needs two samples).
    fn cpu_percent(pid: u32) -> f32 {
        libproc::list_threads(pid)
            .map(|threads| {
                let permille: u64 =
                    threads.iter().map(|thread| u64::from(thread.cpu_usage_permille)).sum();
                permille as f32 / 10.0
            })
            .unwrap_or(0.0)
    }

    /// The degraded description of a process the kernel will not fully
    /// describe to this caller.
    fn short_process_info(pid: u32) -> Result<ProcessInfo, InspectError> {
        let short = libproc::short_info(pid)?;
        let mut info = ProcessInfo::new(short.pid);
        info.ppid = short.ppid;
        info.state = match short.status {
            libproc::BsdStatus::Stopped => ProcessState::Stopped,
            libproc::BsdStatus::Zombie => ProcessState::Zombie,
            _ => ProcessState::Unknown,
        };
        if let Ok(path) = libproc::executable_path(pid) {
            info.exe = path;
        }
        if !short.name.is_empty() {
            info.cmdline = vec![short.name];
        }
        Ok(info)
    }
}

impl ProcessInspector for MacosProcessInspector {
    fn get_process_info(&self, pid: u32) -> Result<ProcessInfo, InspectError> {
        let snapshot = match libproc::task_snapshot(pid) {
            Ok(snapshot) => snapshot,
            Err(InspectError::PermissionDenied(_)) => return Self::short_process_info(pid),
            Err(other) => return Err(other),
        };
        let exe = libproc::executable_path(pid).unwrap_or_default();
        // Arguments are readable for the caller's own processes; fall back to
        // the kernel's process name so `ProcessInfo::name` stays useful.
        let cmdline = match libproc::process_args(pid) {
            Ok(args) if !args.is_empty() => args,
            _ => vec![snapshot.name.clone()],
        };
        let cpu_percent = Self::cpu_percent(pid);
        // Four reads describe the process; they describe one process only if
        // its pid was not recycled between them (see `ensure_same_process`).
        libproc::ensure_same_process(pid, snapshot.start_time)?;
        Ok(ProcessInfo {
            pid: snapshot.pid,
            ppid: snapshot.ppid,
            exe,
            cmdline,
            state: snapshot.process_state(),
            cpu_percent,
            rss_bytes: snapshot.resident_bytes,
            start_time: snapshot.start_time,
        })
    }

    fn enumerate_threads(&self, pid: u32) -> Result<Vec<ThreadInfo>, InspectError> {
        Ok(libproc::list_threads(pid)?
            .into_iter()
            .map(|thread| ThreadInfo {
                // macOS thread ids are 64-bit; they fit in 32 bits for the
                // lifetime of a boot in practice (they count threads created
                // since boot), and the low half is kept if one ever does not.
                tid: u32::try_from(thread.thread_id).unwrap_or(thread.thread_id as u32),
                state: thread.run_state.process_state(),
                // macOS exposes no current syscall without `task_for_pid`.
                syscall_info: None,
                name: thread.name,
            })
            .collect())
    }

    fn enumerate_fds(&self, pid: u32) -> Result<Vec<FdInfo>, InspectError> {
        let (entries, _total) = libproc::list_fds(pid, MAX_FDS_TO_INSPECT)?;
        Ok(entries.iter().map(libproc::MacFdEntry::to_fd_info).collect())
    }

    fn get_process_tree(&self, pid: u32) -> Result<Vec<ProcessInfo>, InspectError> {
        let root = self.get_process_info(pid)?;
        let mut tree = vec![root];
        let mut seen: HashSet<u32> = HashSet::from([pid]);
        let mut pending: VecDeque<u32> = VecDeque::from([pid]);
        while let Some(parent) = pending.pop_front() {
            // A parent whose children cannot be listed (it exited, or the
            // kernel refused) contributes no descendants; the tree is still
            // what could be seen.
            let Ok(children) = libproc::child_pids(parent) else {
                continue;
            };
            for child in children {
                if tree.len() >= MAX_TREE_PROCESSES {
                    return Ok(tree);
                }
                if !seen.insert(child) {
                    continue;
                }
                // A child that exited between the listing and the query is
                // simply not part of the tree any more — nor is a process
                // that received its recycled pid meanwhile, which has another
                // parent.
                if let Ok(info) = self.get_process_info(child) {
                    if info.ppid != parent {
                        continue;
                    }
                    tree.push(info);
                    pending.push_back(child);
                }
            }
        }
        Ok(tree)
    }
}
