// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The processes an agent leaves running in its branch view.
//!
//! An agent's exit does not end its process tree: a `sleep &` in a shell, an
//! MCP server, a `git gc --auto` that detached itself all outlive it. Each of
//! them lives in the view's mount namespace, and while any process does, the
//! namespace — and the bind of the clone in it — stays alive. ZFS then refuses
//! to destroy the clone ("dataset is busy"), so a finished session leaks the
//! clone it prepared (`specs/Task-Resource-Management.md`: nothing a finished
//! session owned may remain).
//!
//! The launcher therefore makes itself a child subreaper before it starts the
//! view ([`adopt_orphans`]), so that whatever the agent leaves behind is
//! re-parented to it rather than to `init`, and once the agent has exited it
//! stops every descendant still inside the view ([`stop_processes_left_in_view`]):
//! `SIGTERM`, a grace period, then `SIGKILL`.
//! See <https://man7.org/linux/man-pages/man2/PR_SET_CHILD_SUBREAPER.2const.html>.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long the leftovers get to exit after `SIGTERM`.
pub(super) const TERM_GRACE: Duration = Duration::from_secs(5);
/// How long the kernel gets to finish them after `SIGKILL`.
pub(super) const KILL_GRACE: Duration = Duration::from_secs(5);

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Make processes orphaned below this one re-parent to it instead of `init`.
///
/// Must happen before the view is started: a process is re-parented when its
/// parent dies, and one re-parented to `init` can no longer be told apart from
/// anybody else's.
pub(super) fn adopt_orphans() {
    // SAFETY: prctl(2) with integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "cannot become a child subreaper: processes the agent leaves behind in its branch \
             view cannot be found and stopped"
        );
    }
}

/// Stop every descendant of this process that is still inside the view, and
/// return the PIDs that outlived both grace periods (empty when none did).
///
/// "Inside" is "not in this process's mount namespace": everything the view
/// started is in the view's namespace or in one nested below it, and it is
/// exactly those namespaces that keep the clone busy. A descendant whose
/// namespace cannot be read is counted as inside.
///
/// Dead processes are not reaped: a zombie holds no mounts, and this process
/// exits right after the teardown, handing any zombies to `init`.
pub(super) fn stop_processes_left_in_view(term_grace: Duration, kill_grace: Duration) -> Vec<i32> {
    let own_namespace = mount_namespace("self");
    let inside = || living_descendants_inside_view(std::process::id() as i32, &own_namespace);
    if inside().is_empty() {
        return Vec::new();
    }
    for (signal, grace) in [(libc::SIGTERM, term_grace), (libc::SIGKILL, kill_grace)] {
        if signal_until_gone(&inside, signal, grace) {
            return Vec::new();
        }
    }
    let remaining = inside();
    tracing::warn!(
        pids = ?remaining,
        "processes the agent left in its branch view are still running after SIGKILL"
    );
    remaining
}

/// Send `signal` to every process `inside` reports — including ones that
/// appear while waiting — until none is left or `grace` runs out. Whether none
/// is left.
fn signal_until_gone(inside: &dyn Fn() -> Vec<i32>, signal: libc::c_int, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    let mut signalled = HashSet::new();
    loop {
        let left = inside();
        if left.is_empty() {
            return true;
        }
        for pid in left {
            if signalled.insert(pid) {
                tracing::debug!(pid, signal, "stopping a process left in the branch view");
                // SAFETY: plain kill(2). `pid` was a living descendant of this
                // process a moment ago.
                unsafe { libc::kill(pid, signal) };
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn living_descendants_inside_view(root: i32, own_namespace: &Option<PathBuf>) -> Vec<i32> {
    living_descendants(root, &process_table())
        .into_iter()
        .filter(|pid| {
            own_namespace.is_none() || mount_namespace(&pid.to_string()) != *own_namespace
        })
        .collect()
}

/// `/proc/<pid>/ns/mnt` (`mnt:[<inode>]`), or `None` when it cannot be read.
fn mount_namespace(pid: &str) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/ns/mnt")).ok()
}

/// What `/proc/<pid>/stat` says about one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcessEntry {
    pid: i32,
    parent: i32,
    state: char,
}

fn process_table() -> Vec<ProcessEntry> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid = entry.ok()?.file_name().to_str()?.parse::<i32>().ok()?;
            let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
            parse_stat(pid, &stat)
        })
        .collect()
}

/// Parse the state and parent PID out of `/proc/<pid>/stat`. The command name
/// is in parentheses and may itself contain spaces and parentheses, so the
/// fields are counted from the *last* `)`.
fn parse_stat(pid: i32, stat: &[u8]) -> Option<ProcessEntry> {
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    let rest = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let parent = fields.next()?.parse().ok()?;
    Some(ProcessEntry { pid, parent, state })
}

/// Every descendant of `root` in `table` that has not exited (zombies and dead
/// tasks hold no mounts), in no particular order.
fn living_descendants(root: i32, table: &[ProcessEntry]) -> Vec<i32> {
    let mut children: HashMap<i32, Vec<&ProcessEntry>> = HashMap::new();
    for entry in table {
        children.entry(entry.parent).or_default().push(entry);
    }
    let mut living = Vec::new();
    let mut pending = vec![root];
    let mut seen = HashSet::from([root]);
    while let Some(parent) = pending.pop() {
        for child in children.get(&parent).into_iter().flatten() {
            if !seen.insert(child.pid) {
                continue;
            }
            if !matches!(child.state, 'Z' | 'X' | 'x') {
                living.push(child.pid);
            }
            pending.push(child.pid);
        }
    }
    living
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pid: i32, parent: i32, state: char) -> ProcessEntry {
        ProcessEntry { pid, parent, state }
    }

    #[test]
    fn stat_fields_are_counted_from_the_last_parenthesis() {
        let stat = b"4242 (we ird) (name)) S 17 4242 4242 0 -1 4194304";
        assert_eq!(parse_stat(4242, stat), Some(entry(4242, 17, 'S')));
        assert_eq!(parse_stat(1, b"garbage"), None);
    }

    /// Grandchildren count, zombies do not (but their children still do), and
    /// nothing outside the subtree is touched.
    #[test]
    fn living_descendants_cover_the_whole_subtree_and_skip_the_dead() {
        let table = [
            entry(10, 1, 'S'),
            entry(11, 10, 'S'),
            entry(12, 11, 'R'),
            entry(13, 10, 'Z'),
            entry(14, 13, 'S'),
            entry(20, 1, 'S'),
            entry(21, 20, 'S'),
        ];
        let mut found = living_descendants(10, &table);
        found.sort_unstable();
        assert_eq!(found, vec![11, 12, 14]);
    }
}
