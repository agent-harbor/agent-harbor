// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process-tree signals of the activity record (Live-Upgrades.md
//! § Generic signals): what the agent's command relays and the session's
//! command-tree supervisor show, for every agent.
//!
//! The runner lists the supervisor's descendants (its own reader, once a
//! second) and hands each listing to [`ProcessTreeObserver::observe`], which
//! returns the [`Signal`]s that move the record from the previous listing to
//! this one:
//!
//! - **Tool executions.** The command-trace shim rewrites the shell commands
//!   the agent spawns into `<relay> --exec <program> -- <argv…>`
//!   (`ah_command_trace_proto::command_relay`), so a command the agent waits on
//!   is a relay inside the agent's tree. The outermost relays under the
//!   supervisor's main child (a relay whose parent is not a relay) are the
//!   tool executions; a relay's own keeper and the command it runs are inside
//!   that one.
//! - **Background.** Every other child of the supervisor: a relay keeper the
//!   relay left behind when its command was taken over or auto-backgrounded,
//!   and a `setsid` job the supervisor, as subreaper, adopted. Each is a
//!   background process until it is gone.
//!
//! The main child is the process the supervisor started, and so the oldest of
//! its children when the observer first sees it: everything else the
//! supervisor holds was adopted later from inside that tree. It is pinned by
//! identity then. Once it is gone (the supervisor reaps it as soon as it
//! exits, while adopted processes still live) there is no main child, so no
//! adopted process is ever promoted to it.
//!
//! What this cannot see, the runner must not claim: without relays (no
//! takeover transport for the session, or an agent whose spawns the shim does
//! not see, such as a Go binary) a running tool shows no relay, so the
//! runner observes `tool_executions` through this only where relays run.

use std::collections::BTreeMap;

use crate::tracker::Signal;

/// The relay binary's file name (`ah_command_trace_proto::command_relay::RELAY_BINARY_NAME`).
pub const RELAY_BINARY: &str = "ah-command-relay";

/// The variable the relay sets on a command it runs in its own place
/// (`ah_command_trace_proto::command_relay::IN_PLACE_ENV`).
pub const IN_PLACE_ENV: &str = "AH_COMMAND_RELAY_IN_PLACE";

/// One process of a listing: a descendant of the supervisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeProcess {
    pub pid: u32,
    pub ppid: u32,
    /// The start time, in any unit that orders processes by start; with the
    /// pid it is the process's identity (a recycled pid starts later).
    pub start: u64,
    /// Whether the process is the session's command relay (see
    /// [`is_relay_argv`]).
    pub relay: bool,
    /// Whether the process is a command the relay ran in its own place: its
    /// argv is the command's, and its exec-time environment holds
    /// [`IN_PLACE_ENV`]. A process inside such a command's tree has it too.
    pub in_place: bool,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// Whether `argv` is a relay invocation of the session whose relay binary is
/// `relay_program`: the shim starts every relay as
/// `<relay_program> --exec <program> -- <argv…>`, and the relay's keeper is a
/// fork of it with the same argv. The argv is read rather than the executable
/// link, which names a replaced binary `… (deleted)` after an upgrade and
/// does not name a relay installed under another file name.
pub fn is_relay_argv(argv: &[String], relay_program: &str) -> bool {
    argv.first().is_some_and(|program| program == relay_program)
        && argv.get(1).is_some_and(|option| option == "--exec")
        && argv.iter().skip(3).any(|arg| arg == "--")
}

/// A process by identity.
type Identity = (u32, u64);

/// Turns successive listings of the supervisor's tree into tracker signals.
#[derive(Debug)]
pub struct ProcessTreeObserver {
    supervisor: u32,
    /// The supervisor's main child, pinned the first time a listing shows a
    /// child of the supervisor.
    main_child: Option<Identity>,
    /// The tool executions of the previous listing, by identity.
    tools: BTreeMap<Identity, String>,
    /// The background processes of the previous listing, by identity.
    background: BTreeMap<Identity, ()>,
}

impl ProcessTreeObserver {
    /// An observer of the tree under the command-tree supervisor `supervisor`.
    pub fn new(supervisor: u32) -> Self {
        Self {
            supervisor,
            main_child: None,
            tools: BTreeMap::new(),
            background: BTreeMap::new(),
        }
    }

    /// The signals that move the record from the previous listing to
    /// `listing` (every live descendant of the supervisor). Ends come before
    /// starts, so a relay that became a background keeper leaves the tool
    /// executions before it joins the background.
    pub fn observe(&mut self, listing: &[TreeProcess]) -> Vec<Signal> {
        if self.main_child.is_none() {
            self.main_child = listing
                .iter()
                .filter(|p| p.ppid == self.supervisor)
                .min_by_key(|p| (p.start, p.pid))
                .map(|p| (p.pid, p.start));
        }
        let (tools, background) = self.classify(listing);
        let mut signals = Vec::new();

        for identity in self.tools.keys().filter(|id| !tools.contains_key(id)) {
            signals.push(Signal::ToolFinished {
                id: tool_id(*identity),
            });
        }
        for identity in self.background.keys().filter(|id| !background.contains_key(id)) {
            signals.push(Signal::BackgroundEnded { pid: identity.0 });
        }
        for (identity, command) in tools.iter().filter(|(id, _)| !self.tools.contains_key(id)) {
            signals.push(Signal::ToolStarted {
                id: tool_id(*identity),
                command: command.clone(),
            });
        }
        for (identity, process) in
            background.iter().filter(|(id, _)| !self.background.contains_key(id))
        {
            signals.push(Signal::BackgroundStarted {
                pid: identity.0,
                command: process.command.clone(),
                cwd: process.cwd.clone(),
            });
        }

        self.tools = tools;
        self.background = background.into_keys().map(|identity| (identity, ())).collect();
        signals
    }

    /// The tool executions (by identity, with their command) and the
    /// background processes of one listing.
    fn classify(
        &self,
        listing: &[TreeProcess],
    ) -> (BTreeMap<Identity, String>, BTreeMap<Identity, Background>) {
        let by_pid: BTreeMap<u32, &TreeProcess> = listing.iter().map(|p| (p.pid, p)).collect();
        // The pinned main child, if this listing still shows it.
        let main_child = self
            .main_child
            .filter(|(pid, start)| by_pid.get(pid).is_some_and(|p| p.start == *start))
            .map(|(pid, _)| pid);

        let mut tools = BTreeMap::new();
        let mut background = BTreeMap::new();
        for process in listing {
            let identity = (process.pid, process.start);
            if process.ppid == self.supervisor {
                if Some(identity) != self.main_child {
                    background.insert(
                        identity,
                        Background {
                            command: command_text(process),
                            cwd: process.cwd.clone(),
                        },
                    );
                }
                continue;
            }
            // A command run in place is a relay's command with no relay above it;
            // its descendants carry the marker too and are inside it.
            let parent_is_relay =
                by_pid.get(&process.ppid).is_some_and(|parent| parent.relay || parent.in_place);
            if (process.relay || process.in_place)
                && !parent_is_relay
                && main_child.is_some_and(|main| descends_from(process, main, &by_pid))
            {
                tools.insert(identity, command_text(process));
            }
        }
        (tools, background)
    }
}

#[derive(Debug)]
struct Background {
    command: String,
    cwd: Option<String>,
}

/// A tool execution's id in the record: the relay's identity, so a recycled
/// pid is a new execution.
fn tool_id((pid, start): Identity) -> String {
    format!("relay:{pid}:{start}")
}

/// Whether `process` is `ancestor` or below it in `by_pid`. A parent chain
/// that leaves the listing, or that does not get older at every step (a
/// recycled pid), ends the walk.
fn descends_from(
    process: &TreeProcess,
    ancestor: u32,
    by_pid: &BTreeMap<u32, &TreeProcess>,
) -> bool {
    let mut current = process;
    for _ in 0..by_pid.len() {
        if current.ppid == ancestor {
            return true;
        }
        match by_pid.get(&current.ppid) {
            Some(parent) if parent.start <= current.start => current = parent,
            _ => return false,
        }
    }
    false
}

/// The live descendants of `supervisor`, read from `/proc` (proc(5)): each
/// process's parent and start time from `/proc/<pid>/stat`, its argv from
/// `cmdline` (a relay when [`is_relay_argv`] holds for `relay_program`), and
/// its working directory from `cwd`. `None` when `supervisor` is gone or its
/// tree cannot be read, so the runner cannot take a failed listing for an
/// empty tree.
///
/// The tree is walked down from the supervisor through each thread's
/// `task/<tid>/children` list, so a listing reads only the session's own
/// processes; a kernel without those lists (`CONFIG_PROC_CHILDREN`) is read by
/// scanning `/proc`. A process that exits while it is read is left out, and so
/// is a zombie (it runs nothing).
#[cfg(target_os = "linux")]
pub fn list_descendants(supervisor: u32, relay_program: Option<&str>) -> Option<Vec<TreeProcess>> {
    let supervisor_stat = read_stat(supervisor)?;
    if supervisor_stat.zombie {
        return None;
    }
    let members = match children_of(supervisor) {
        Some(_) => walk_children(supervisor),
        None => scan_descendants(supervisor)?,
    };

    let proc_path = |pid: u32, name: &str| std::path::PathBuf::from(format!("/proc/{pid}/{name}"));
    Some(
        members
            .into_iter()
            .filter(|(_, stat)| !stat.zombie)
            .map(|(pid, stat)| {
                let argv: Vec<String> = std::fs::read(proc_path(pid, "cmdline"))
                    .map(|bytes| {
                        bytes
                            .split(|byte| *byte == 0)
                            .filter(|arg| !arg.is_empty())
                            .map(|arg| String::from_utf8_lossy(arg).into_owned())
                            .collect()
                    })
                    .unwrap_or_default();
                let relay = relay_program.is_some_and(|relay| is_relay_argv(&argv, relay));
                let in_place = has_in_place_marker(pid);
                let cwd = std::fs::read_link(proc_path(pid, "cwd"))
                    .ok()
                    .map(|cwd| cwd.to_string_lossy().into_owned());
                TreeProcess {
                    pid,
                    ppid: stat.ppid,
                    start: stat.start,
                    relay,
                    in_place,
                    argv,
                    cwd,
                }
            })
            .collect(),
    )
}

/// Whether `/proc/<pid>/environ` (the environment the process was executed
/// with) holds [`IN_PLACE_ENV`]. Unreadable (another user's process, one that
/// exited) reads as not marked, which is the conservative side for a process
/// that was a command's own: it then shows no tool execution, as before.
#[cfg(target_os = "linux")]
fn has_in_place_marker(pid: u32) -> bool {
    use std::io::Read;
    // The first 256 KiB: the marker is appended to the environment, so a huge
    // environment is read to its end only up to this bound.
    let Ok(file) = std::fs::File::open(format!("/proc/{pid}/environ")) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut bytes).is_err() {
        return false;
    }
    let marker = [IN_PLACE_ENV.as_bytes(), b"=1"].concat();
    bytes.split(|byte| *byte == 0).any(|entry| entry == marker.as_slice())
}

/// The descendants of `root` (not `root` itself), walked down through the
/// children lists. A process whose stat cannot be read has exited and is left
/// out with its subtree.
#[cfg(target_os = "linux")]
fn walk_children(root: u32) -> Vec<(u32, Stat)> {
    let mut members = Vec::new();
    let mut pending = children_of(root).unwrap_or_default();
    let mut seen = std::collections::BTreeSet::from([root]);
    while let Some(pid) = pending.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(stat) = read_stat(pid) {
            pending.extend(children_of(pid).unwrap_or_default());
            members.push((pid, stat));
        }
    }
    members
}

/// The children of `pid`: the union of its threads' `children` lists. `None`
/// when the lists do not exist (or `pid` is gone).
#[cfg(target_os = "linux")]
fn children_of(pid: u32) -> Option<Vec<u32>> {
    let mut children = Vec::new();
    let mut any = false;
    for task in std::fs::read_dir(format!("/proc/{pid}/task")).ok()?.flatten() {
        let Ok(list) = std::fs::read_to_string(task.path().join("children")) else {
            continue;
        };
        any = true;
        children.extend(list.split_whitespace().filter_map(|child| child.parse::<u32>().ok()));
    }
    any.then_some(children)
}

/// The descendants of `root` (not `root` itself) by scanning every process's
/// parent: the fallback for a kernel without children lists. Marking repeats
/// until no process joins, since a child can have a lower pid than its parent.
#[cfg(target_os = "linux")]
fn scan_descendants(root: u32) -> Option<Vec<(u32, Stat)>> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if let Some(stat) = read_stat(pid) {
            all.push((pid, stat));
        }
    }
    let mut members = std::collections::BTreeSet::from([root]);
    loop {
        let before = members.len();
        for (pid, stat) in &all {
            if members.contains(&stat.ppid) {
                members.insert(*pid);
            }
        }
        if members.len() == before {
            break;
        }
    }
    Some(
        all.into_iter()
            .filter(|(pid, _)| *pid != root && members.contains(pid))
            .collect(),
    )
}

#[cfg(target_os = "linux")]
struct Stat {
    ppid: u32,
    start: u64,
    zombie: bool,
}

/// `/proc/<pid>/stat`'s state, parent and start time. The command name in
/// parentheses may itself hold spaces and parentheses, so the fields are read
/// after the last `)`: state, ppid, … and starttime as the 20th of them
/// (field 22 of proc(5)).
#[cfg(target_os = "linux")]
fn read_stat(pid: u32) -> Option<Stat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().collect();
    Some(Stat {
        zombie: matches!(*fields.first()?, "Z" | "X"),
        ppid: fields.get(1)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

/// What a process runs, for the record: a relay's command (its argv after
/// `--`), anything else's whole argv.
fn command_text(process: &TreeProcess) -> String {
    let argv = if process.relay {
        process
            .argv
            .iter()
            .position(|arg| arg == "--")
            .map_or(&process.argv[..], |separator| {
                &process.argv[separator + 1..]
            })
    } else {
        &process.argv[..]
    };
    argv.join(" ")
}
