// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process table as `/proc` describes it: who is whose child, who has
//! exited, and when each process started.
//!
//! Field layout: <https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>.

use std::collections::{HashMap, HashSet};

/// What `/proc/<pid>/stat` says about one process (or, read from
/// `/proc/<pid>/task/<tid>/stat`, one thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) pid: i32,
    pub(super) parent: i32,
    pub(super) process_group: i32,
    pub(super) state: char,
    /// Clock ticks after boot. Together with the PID it names one process
    /// for good: a recycled PID always belongs to a process that started
    /// later.
    pub(super) start_time: u64,
}

impl Entry {
    /// Whether this task has exited (a zombie, or dead).
    pub(super) fn exited(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x')
    }
}

/// Parse `/proc/<pid>/stat`. The command name is in parentheses and may itself
/// contain spaces and parentheses, so the fields are counted from the *last*
/// `)`: field 3 (state) is the first after it, field 22 (`starttime`) the 20th.
pub(super) fn parse_stat(pid: i32, stat: &[u8]) -> Option<Entry> {
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    let rest = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let fields: Vec<&str> = rest.split_ascii_whitespace().collect();
    Some(Entry {
        pid,
        state: fields.first()?.chars().next()?,
        parent: fields.get(1)?.parse().ok()?,
        process_group: fields.get(2)?.parse().ok()?,
        start_time: fields.get(19)?.parse().ok()?,
    })
}

/// `/proc/<pid>/stat`, parsed; `None` once the process is gone (or the
/// file cannot be read).
pub(super) fn read_entry(pid: i32) -> Option<Entry> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(pid, &stat)
}

/// Every process `/proc` lists.
pub(super) fn process_table() -> Vec<Entry> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid = entry.ok()?.file_name().to_str()?.parse::<i32>().ok()?;
            read_entry(pid)
        })
        .collect()
}

/// Every descendant of `root` in `table`, exited or not, parents before
/// their children. An exited process is walked through: its children (if it
/// has not been reaped yet, they have not been re-parented yet) are still
/// descendants.
pub(super) fn descendants(root: i32, table: &[Entry]) -> Vec<Entry> {
    let mut children: HashMap<i32, Vec<&Entry>> = HashMap::new();
    for entry in table {
        children.entry(entry.parent).or_default().push(entry);
    }
    let mut found = Vec::new();
    let mut pending = vec![root];
    let mut seen = HashSet::from([root]);
    while let Some(parent) = pending.pop() {
        for child in children.get(&parent).into_iter().flatten() {
            if seen.insert(child.pid) {
                found.push(**child);
                pending.push(child.pid);
            }
        }
    }
    found
}

/// A task of the process `entry` describes that has not exited: the process
/// itself while it runs. A zombie thread-group leader whose other threads
/// still run (its main thread called `pthread_exit`) is a running process
/// too — `/proc/<pid>/stat` reports the leader's state, `Z`, but the process
/// still holds everything a process holds, mount namespace included — so
/// one of those threads is returned. `None` once every thread has exited.
pub(super) fn living_task(entry: &Entry) -> Option<i32> {
    if !entry.exited() {
        return Some(entry.pid);
    }
    if entry.state != 'Z' {
        return None;
    }
    let tasks = std::fs::read_dir(format!("/proc/{}/task", entry.pid)).ok()?;
    tasks
        .filter_map(|task| task.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .filter(|tid| *tid != entry.pid)
        .find(|tid| {
            std::fs::read(format!("/proc/{}/task/{tid}/stat", entry.pid))
                .ok()
                .and_then(|stat| parse_stat(*tid, &stat))
                .is_some_and(|thread| !thread.exited())
        })
}
