// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which traced processes are the agent's **commands**: the one definition the
//! project keeps (`specs/Agent-Anti-Halting.md` § "Live command execution: the
//! monitor in the recorder", "What a command is" and "Who the agent is";
//! `specs/AHR-Event-Fusion.md` § "How the shim identifies top-level
//! executions").
//!
//! [`CommandPlacement`] places every process the command-trace shim reports:
//! agent-side (the agent's own runtime and the plumbing that launches it), the
//! root of a command (a shell on a command string an agent-side process
//! starts), a member of a command's tree, or unrelated to the agent. The rule
//! itself is described in [`super::live_anti_halting`]'s module documentation,
//! whose monitor is one user of this type; the recorder's command-trace
//! snapshot trigger and its `ah.command_exec` spans are the other, through
//! [`AgentCommands`], so the two never disagree about what a command is.
//!
//! The placement is a state machine fed one `CommandStart` / `CommandEnd` at a
//! time, in the order its owner receives them. Every process reports on its
//! own connection, so the order is not the order the processes started in; a
//! process whose parent is not placed yet is placed by walking its ancestry
//! with a [`ProcessInspector`]. What it decides comes back as [`Placement`]s,
//! in the order they were decided, because placing one process can place
//! several (its ancestors, the commands a launcher turned out to launch).

use std::collections::{HashMap, HashSet};

use ah_command_trace_proto::command_selection::{
    agent_internal_shell, invokes_shell_command, is_package_script, is_shell_image,
};
use ah_command_trace_proto::{CommandEnd, CommandStart, Request, UNATTRIBUTED_COMMAND_ID};
use ah_core::task_manager::SessionEvent;
use ah_proc_inspect::ProcessInspector;
use tracing::{debug, warn};

use super::live_anti_halting::ReportedAgent;

/// The most processes remembered as agent-side (the agent and its launch
/// plumbing, and what agent-side shells run): a handful per session.
pub(crate) const MAX_AGENT_SIDE: usize = 4096;

/// How far up from a marked agent the launch chain is followed to the agent
/// host.
const MAX_LAUNCH_HOPS: usize = 64;

/// The most processes tracked as members of one command's tree.
const MAX_TREE_MEMBERS: usize = 4096;

/// The most parent links remembered from `CommandStart`s (a cache in front of
/// inspecting the process).
const MAX_REMEMBERED_PARENTS: usize = 4096;

/// The most commands placed and not yet ended. A command whose end is never
/// reported (its image ran no exit hook and its parent no `wait` hook) would
/// otherwise stay forever; past this, the commands whose process is gone are
/// forgotten.
const MAX_PLACED_COMMANDS: usize = 4096;

/// The argument the recorder's command supervisor is re-executed with
/// (`ah_proc_contain::command_supervisor::ARGUMENT`): the supervisor stands
/// between the recorder and the recorded command on Unix.
#[cfg(unix)]
const COMMAND_SUPERVISOR_ARGUMENT: Option<&str> =
    Some(ah_proc_contain::command_supervisor::ARGUMENT);
#[cfg(not(unix))]
const COMMAND_SUPERVISOR_ARGUMENT: Option<&str> = None;

/// A process known to be the agent: the agent's own runtime, the plumbing
/// that launches it, and what it runs that is not a command.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AgentSide {
    /// Its (latest) image is a shell.
    shell: bool,
    /// Agent-side only because an agent-side process started it and it is
    /// not a command string — which a **forked** process is until it
    /// executes its program: the shim in the forked child reports it with
    /// its parent's own argument vector first. When it then executes a
    /// command string, it is a command after all.
    by_parentage: bool,
    /// One of the agent's internal shells ([`StartMarks::internal`]: a hook,
    /// a shell-environment snapshot, a helper's package script) or started
    /// inside one: nothing in it is a command.
    internal: bool,
}

impl AgentSide {
    /// The agent itself or its launch plumbing.
    fn launcher(shell: bool) -> Self {
        Self {
            shell,
            ..Self::default()
        }
    }
}

/// What a process's start says about it beyond its image: read from its
/// environment (and, for the agent's internal shells, its argument vector)
/// when the start is reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StartMarks {
    /// An Agent Harbor launcher marked this process as the agent or its
    /// launch wrapper (`ah_command_trace_proto::is_launched_agent`).
    pub(crate) launched_agent: bool,
    /// Why, if it is a shell the agent runs for itself rather than a command
    /// it waits on ([`agent_internal_shell`]).
    pub(crate) internal: Option<&'static str>,
    /// A package runner's script ([`is_package_script`]): launch plumbing.
    pub(crate) package_script: bool,
    /// The agent (and its version) the process's environment says ran it.
    pub(crate) reported_agent: Option<ReportedAgent>,
}

impl StartMarks {
    pub(crate) fn read(args: &[Vec<u8>], env: &[Vec<u8>], ppid: u32) -> Self {
        Self {
            launched_agent: ah_command_trace_proto::is_launched_agent(env, ppid),
            internal: agent_internal_shell(args, env),
            package_script: is_package_script(args, env),
            reported_agent: ReportedAgent::from_env(env),
        }
    }
}

/// One traced process's start, as [`CommandPlacement::started`] reads it.
#[derive(Debug, Clone)]
pub(crate) struct TracedStart<'a> {
    /// The shim's id for the process (`command_id_for_pid`), or
    /// [`UNATTRIBUTED_COMMAND_ID`].
    pub(crate) command_id: u64,
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    pub(crate) executable: &'a str,
    pub(crate) args: &'a [String],
    pub(crate) marks: StartMarks,
}

/// A fingerprint of a process's argument vector, to tell a forked child
/// (which reports its parent's) from a process that executed its own. The
/// image is left out: a process's reports spell it differently (the program
/// as its spawner named it, `current_exe()`, the inspector's canonical path).
fn argv_fingerprint(args: &[String]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    args.hash(&mut hasher);
    hasher.finish()
}

/// How many argument vectors [`CommandPlacement`] remembers per process: one
/// per exec, and a process rarely executes more than a launcher and its
/// program.
const MAX_ARGV_PER_PROCESS: usize = 4;

/// What [`CommandPlacement`] decided about a reported process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Placement {
    /// A new command: `pid`, started by the agent-side `ppid`. Its tree is
    /// tracked from now on; an owner that does not track it says so with
    /// [`CommandPlacement::decline`].
    Command {
        key: u64,
        pid: u32,
        ppid: u32,
        executable: String,
        args: Vec<String>,
        reported_agent: Option<ReportedAgent>,
    },
    /// A later report about the command `key`'s own process (it executed
    /// another image, or reported itself after its parent did).
    Restarted {
        key: u64,
        executable: String,
        args: Vec<String>,
    },
    /// `pid` was started inside the tree of the command `root`.
    Joined {
        root: u64,
        pid: u32,
        executable: String,
        args: Vec<String>,
    },
    /// The command `key` (process `pid`) is not a command after all: it
    /// launches the agent. Its tree is no longer tracked.
    Released {
        key: u64,
        pid: u32,
        reason: &'static str,
    },
}

/// Where [`CommandPlacement::place_ancestry`] found a process.
enum Placed {
    /// Agent-side.
    AgentSide(AgentSide),
    /// In the tree of the command with this key.
    Tree(u64),
    /// Not under the agent (or not placeable).
    Unrelated,
}

/// A command's tree: its root process and the processes started inside it.
#[derive(Debug, Clone)]
struct PlacedTree {
    pid: u32,
    members: Vec<u32>,
}

/// The placement of one session's traced processes (module documentation).
#[derive(Debug, Default)]
pub(crate) struct CommandPlacement {
    /// The process hosting the recording (the recorder): what it starts, or
    /// the command supervisor it starts starts, is the recorded command.
    /// Without one (a synthetic feed) every command-string shell outside a
    /// command's tree is a command.
    agent_host_pid: Option<u32>,
    /// For log lines.
    session_id: String,
    /// pid → (parent, whether its latest image is a shell), from the starts.
    parents: HashMap<u32, (u32, bool)>,
    /// pid → fingerprints of the argument vectors it was reported with, in
    /// any order (each report arrives on its own connection): a forked child
    /// reports itself with one of its parent's until it executes
    /// ([`argv_fingerprint`]).
    argv: HashMap<u32, Vec<u64>>,
    supervisors: HashSet<u32>,
    pub(crate) agent_side: HashMap<u32, AgentSide>,
    /// [`Self::place_ancestry`] is judging ancestors (it does not recurse).
    placing: bool,
    trees: HashMap<u64, PlacedTree>,
    root_pids: HashMap<u32, u64>,
    members: HashMap<u32, u64>,
    agent_side_full_warned: bool,
    /// What the current call decided, in order.
    decided: Vec<Placement>,
}

impl CommandPlacement {
    /// A placement for the session `session_id`, whose recorded command the
    /// process `agent_host_pid` starts.
    pub(crate) fn new(agent_host_pid: Option<u32>, session_id: impl Into<String>) -> Self {
        Self {
            agent_host_pid,
            session_id: session_id.into(),
            ..Self::default()
        }
    }

    /// Place the process whose start was reported. Returns what was decided,
    /// in order: about it, and about the processes placing it placed.
    pub(crate) fn started(
        &mut self,
        start: TracedStart<'_>,
        inspector: &dyn ProcessInspector,
    ) -> Vec<Placement> {
        self.judge(start, inspector);
        std::mem::take(&mut self.decided)
    }

    /// The process `command_id` names ended. Returns the command's key when
    /// it was a command's root (its tree is no longer tracked).
    pub(crate) fn ended(&mut self, command_id: u64) -> Option<u64> {
        let pid = u32::try_from(command_id).ok().filter(|pid| *pid != 0);
        if let Some(pid) = pid {
            // An agent-side process ended; its pid may name another process
            // next.
            self.agent_side.remove(&pid);
        }
        if command_id != UNATTRIBUTED_COMMAND_ID && self.trees.contains_key(&command_id) {
            self.forget(command_id);
            return Some(command_id);
        }
        // A member of a command's tree ended: it no longer belongs to it.
        if let Some(pid) = pid {
            if let Some(root) = self.members.remove(&pid) {
                if let Some(tree) = self.trees.get_mut(&root) {
                    tree.members.retain(|member| *member != pid);
                }
            }
        }
        None
    }

    /// The owner does not track the command `key` it was just told of (it
    /// could not be monitored): it is placed as if it had never been one.
    pub(crate) fn decline(&mut self, key: u64) {
        self.forget(key);
    }

    /// Stop tracking the command `key`'s tree: it ended, or its owner released
    /// it.
    pub(crate) fn forget(&mut self, key: u64) {
        let Some(tree) = self.trees.remove(&key) else {
            return;
        };
        self.root_pids.remove(&tree.pid);
        for member in &tree.members {
            self.members.remove(member);
        }
    }

    /// Forget every command's tree (session end).
    pub(crate) fn forget_all(&mut self) {
        self.trees.clear();
        self.root_pids.clear();
        self.members.clear();
    }

    /// The command whose tree `pid` is the root or a member of.
    pub(crate) fn tree_of(&self, pid: u32) -> Option<u64> {
        self.root_pids.get(&pid).or_else(|| self.members.get(&pid)).copied()
    }

    /// The command whose tree `pid` is a member (not the root) of.
    pub(crate) fn member_of(&self, pid: u32) -> Option<u64> {
        self.members.get(&pid).copied()
    }

    /// Fold into the new command `key` the processes whose start reached the
    /// placement first although they were started inside it — the shim
    /// reports each process on its own connection, so a shell's forked
    /// subshell can be reported before the shell: any command that was taken
    /// for one meanwhile (unless `keep_apart` says it stays as it is), and the
    /// processes already known to descend from it. Returns the commands
    /// folded in (key and pid); they are no longer commands.
    pub(crate) fn adopt_into(
        &mut self,
        key: u64,
        keep_apart: impl Fn(u64) -> bool,
    ) -> Vec<(u64, u32)> {
        let Some(pid) = self.trees.get(&key).map(|tree| tree.pid) else {
            return Vec::new();
        };
        let mut descendants = Vec::new();
        let mut frontier = vec![pid];
        while let Some(parent) = frontier.pop() {
            for (child, (child_parent, _)) in &self.parents {
                if *child_parent == parent
                    && *child != pid
                    && !descendants.contains(child)
                    && descendants.len() < MAX_TREE_MEMBERS
                    && !self.agent_side.contains_key(child)
                    && !self.members.contains_key(child)
                    && !self.root_pids.contains_key(child)
                {
                    descendants.push(*child);
                    frontier.push(*child);
                }
            }
        }
        self.add_members(key, descendants);
        let adopted: Vec<(u64, u32)> = self
            .trees
            .iter()
            .filter(|(other, tree)| {
                **other != key
                    && self.parents.get(&tree.pid).map(|(parent, _)| *parent) == Some(pid)
                    && !keep_apart(**other)
            })
            .map(|(other, tree)| (*other, tree.pid))
            .collect();
        for (other, _) in &adopted {
            let Some(mut child) = self.trees.remove(other) else {
                continue;
            };
            self.root_pids.remove(&child.pid);
            let mut moved = vec![child.pid];
            moved.append(&mut child.members);
            self.add_members(key, moved);
        }
        adopted
    }

    fn add_members(&mut self, key: u64, pids: Vec<u32>) {
        if let Some(tree) = self.trees.get_mut(&key) {
            for member in pids {
                if tree.members.len() < MAX_TREE_MEMBERS {
                    tree.members.push(member);
                    self.members.insert(member, key);
                }
            }
        }
    }

    fn judge(&mut self, start: TracedStart<'_>, inspector: &dyn ProcessInspector) {
        let TracedStart {
            command_id,
            pid,
            ppid,
            executable,
            args,
            marks,
        } = start;
        let key = if command_id == UNATTRIBUTED_COMMAND_ID {
            u64::from(pid)
        } else {
            command_id
        };
        let shell = is_shell_image(executable, args);
        // Not the arguments: a command line can carry credentials.
        tracing::trace!(
            component = "ah-agents",
            operation = "command_placement",
            pid,
            ppid,
            command_id,
            launched_agent = marks.launched_agent,
            internal = marks.internal,
            executable,
            "a traced process started"
        );
        if self.parents.len() >= MAX_REMEMBERED_PARENTS {
            self.parents.clear();
            self.argv.clear();
            self.supervisors.clear();
        }
        self.parents.insert(pid, (ppid, shell));
        // A child reporting its parent's own argument vector is a fork that
        // has not executed anything yet (`specs/Agent-Anti-Halting.md`, "Who
        // the agent is": a forked child is re-judged when it executes). Its
        // parent's command string is not its own.
        let fingerprint = argv_fingerprint(args);
        let forked =
            pid != ppid && self.argv.get(&ppid).is_some_and(|known| known.contains(&fingerprint));
        let known = self.argv.entry(pid).or_default();
        if !known.contains(&fingerprint) {
            if known.len() >= MAX_ARGV_PER_PROCESS {
                known.remove(0);
            }
            known.push(fingerprint);
        }
        if COMMAND_SUPERVISOR_ARGUMENT.is_some_and(|marker| args.iter().any(|arg| arg == marker)) {
            self.supervisors.insert(pid);
        }

        // An Agent Harbor launcher marked it: the agent (or its launch
        // wrapper), and everything between it and the host launches it.
        if marks.launched_agent {
            self.agent_launched(pid, ppid, shell, inspector);
            return;
        }

        // The takeover transport's relay names the command it runs in its own
        // argument vector, but it is launch plumbing between the agent and
        // that command: the shell it starts is the command
        // (`ah_command_trace_proto::command_relay`).
        let command_string = invokes_shell_command(executable, args)
            && !ah_command_trace_proto::command_relay::is_command_relay(executable, args);

        // A later report about a command's process (it exec'ed, or reported
        // itself after its parent did) is about the same command.
        if self.trees.contains_key(&key) {
            self.decided.push(Placement::Restarted {
                key,
                executable: executable.to_owned(),
                args: args.to_vec(),
            });
            return;
        }
        // An agent-side process that exec'ed is still agent-side — unless it
        // was one only by parentage, and what it executes now is a command
        // string: a forked child reports itself with its parent's argv before
        // it executes what it runs.
        if let Some(side) = self.agent_side.get_mut(&pid) {
            // What it executes may show it is one of the agent's internal
            // shells (a forked child executing a hook): so is all it runs.
            if marks.internal.is_some() {
                side.internal = true;
            }
            if side.by_parentage && !side.internal && command_string {
                self.agent_side.remove(&pid);
            } else {
                side.shell = shell;
                return;
            }
        }
        // A process started inside a command's tree is part of it.
        if let Some(root) = self.tree_of(ppid) {
            self.join_tree(root, pid, executable, args);
            return;
        }
        // The recorded command is the agent.
        if self.is_recorded_command(ppid, inspector) {
            self.insert_agent_side(pid, AgentSide::launcher(shell), inspector);
            return;
        }

        // Its parent's place. Without an agent host (a synthetic feed) every
        // command-string shell outside a command's tree is a command.
        let parent = match self.agent_side.get(&ppid).copied() {
            Some(side) => side,
            None if self.agent_host_pid.is_none() => {
                if !command_string {
                    return;
                }
                AgentSide::default()
            }
            // Placed later, if a shell it starts needs it to be.
            None if !command_string => return,
            None => match self.place_ancestry(ppid, inspector) {
                Placed::AgentSide(side) => side,
                Placed::Tree(root) => {
                    self.join_tree(root, pid, executable, args);
                    return;
                }
                Placed::Unrelated => {
                    debug!(
                        component = "ah-agents",
                        operation = "command_placement",
                        pid,
                        ppid,
                        "a shell started outside the agent's process tree; not a command"
                    );
                    return;
                }
            },
        };
        // Everything the agent runs that is not a command string is the
        // agent's own runtime — a relaunch of itself, the native binary its
        // package wrapper starts, a language or MCP server — and nothing
        // inside one of its internal shells is a command.
        if parent.internal || !command_string || forked {
            self.insert_agent_side(
                pid,
                AgentSide {
                    shell,
                    by_parentage: true,
                    internal: parent.internal,
                },
                inspector,
            );
            return;
        }
        if marks.package_script {
            debug!(
                component = "ah-agents",
                operation = "command_placement",
                session_id = %self.session_id,
                pid,
                "not a command: a package runner's script starting a package's program (the \
                 agent, or a helper such as an MCP server); what that program runs is"
            );
            self.insert_agent_side(pid, AgentSide::launcher(shell), inspector);
            return;
        }
        if let Some(reason) = marks.internal {
            debug!(
                component = "ah-agents",
                operation = "command_placement",
                session_id = %self.session_id,
                pid,
                "not a command: {reason}"
            );
            self.insert_agent_side(
                pid,
                AgentSide {
                    shell,
                    by_parentage: false,
                    internal: true,
                },
                inspector,
            );
            return;
        }
        if self.trees.len() >= MAX_PLACED_COMMANDS {
            let gone: Vec<u64> = self
                .trees
                .iter()
                .filter(|(_, tree)| inspector.get_process_info(tree.pid).is_err())
                .map(|(key, _)| *key)
                .collect();
            for key in gone {
                self.forget(key);
            }
            if self.trees.len() >= MAX_PLACED_COMMANDS {
                return;
            }
        }
        self.trees.insert(
            key,
            PlacedTree {
                pid,
                members: Vec::new(),
            },
        );
        self.root_pids.insert(pid, key);
        self.decided.push(Placement::Command {
            key,
            pid,
            ppid,
            executable: executable.to_owned(),
            args: args.to_vec(),
            reported_agent: marks.reported_agent,
        });
    }

    /// `pid` was started inside the tree of the command `root`.
    fn join_tree(&mut self, root: u64, pid: u32, executable: &str, args: &[String]) {
        if self.members.contains_key(&pid) || self.root_pids.contains_key(&pid) {
            return;
        }
        self.add_members(root, vec![pid]);
        self.decided.push(Placement::Joined {
            root,
            pid,
            executable: executable.to_owned(),
            args: args.to_vec(),
        });
    }

    /// Place `ppid` — a process the reports have not placed yet: its start
    /// not reported yet (each process reports on its own connection, so a
    /// child can be heard of first), or never (an untraced image between
    /// traced ones) — by walking up its ancestry with the inspector to a
    /// process that is placed, then judging each process on the way down as
    /// if its start had been reported, from what the inspector reads of it.
    fn place_ancestry(&mut self, ppid: u32, inspector: &dyn ProcessInspector) -> Placed {
        if self.placing {
            return Placed::Unrelated;
        }
        let mut chain = Vec::new();
        let mut current = ppid;
        let mut reached = false;
        for _ in 0..MAX_LAUNCH_HOPS {
            if current <= 1 {
                break;
            }
            if Some(current) == self.agent_host_pid
                || self.agent_side.contains_key(&current)
                || self.tree_of(current).is_some()
            {
                reached = true;
                break;
            }
            chain.push(current);
            current = match self.parents.get(&current) {
                Some((parent, _)) => *parent,
                None => match inspector.get_process_info(current) {
                    Ok(info) => info.ppid,
                    Err(_) => break,
                },
            };
        }
        if !reached {
            return Placed::Unrelated;
        }
        self.placing = true;
        for &pid in chain.iter().rev() {
            let Ok(info) = inspector.get_process_info(pid) else {
                break;
            };
            let executable = info.exe.to_string_lossy().into_owned();
            self.judge(
                TracedStart {
                    command_id: u64::from(pid),
                    pid,
                    ppid: info.ppid,
                    executable: &executable,
                    args: &info.cmdline,
                    marks: StartMarks::default(),
                },
                inspector,
            );
        }
        self.placing = false;
        if let Some(root) = self.tree_of(ppid) {
            return Placed::Tree(root);
        }
        match self.agent_side.get(&ppid) {
            Some(side) => Placed::AgentSide(*side),
            None => Placed::Unrelated,
        }
    }

    /// Remember `pid` as agent-side. Entries leave at their process's end;
    /// a full table first forgets the processes that are gone without a
    /// reported end.
    fn insert_agent_side(&mut self, pid: u32, side: AgentSide, inspector: &dyn ProcessInspector) {
        if self.agent_side.len() >= MAX_AGENT_SIDE && !self.agent_side.contains_key(&pid) {
            self.agent_side.retain(|known, _| inspector.get_process_info(*known).is_ok());
        }
        if self.agent_side.len() >= MAX_AGENT_SIDE && !self.agent_side.contains_key(&pid) {
            if !self.agent_side_full_warned {
                self.agent_side_full_warned = true;
                warn!(
                    component = "ah-agents",
                    operation = "command_placement",
                    session_id = %self.session_id,
                    "too many agent-side processes are remembered; shells further ones start \
                     are not taken for commands"
                );
            }
            return;
        }
        self.agent_side.insert(pid, side);
    }

    /// `pid`, started by `ppid`, was marked by an Agent Harbor launcher as
    /// the agent or its launch wrapper. It is agent-side, and so is every
    /// process between it and the agent host: they launch it. A command
    /// those were taken for (a launch wrapper is a command-string shell) is
    /// released.
    fn agent_launched(
        &mut self,
        pid: u32,
        ppid: u32,
        shell: bool,
        inspector: &dyn ProcessInspector,
    ) {
        if let Some(root) = self.tree_of(pid) {
            self.release(root, "it is the agent's launcher");
        }
        self.insert_agent_side(pid, AgentSide::launcher(shell), inspector);
        let mut current = ppid;
        for _ in 0..MAX_LAUNCH_HOPS {
            if current == 0 || Some(current) == self.agent_host_pid {
                break;
            }
            if let Some(root) = self.tree_of(current) {
                self.release(root, "it launches the agent");
            }
            if self.agent_side.get(&current).is_some_and(|side| !side.by_parentage) {
                break;
            }
            let (parent, shell) = match self.parents.get(&current).copied() {
                Some(known) => known,
                None => match inspector.get_process_info(current) {
                    Ok(info) => (
                        info.ppid,
                        is_shell_image(&info.exe.to_string_lossy(), &info.cmdline),
                    ),
                    Err(_) => {
                        self.insert_agent_side(current, AgentSide::launcher(false), inspector);
                        break;
                    }
                },
            };
            self.insert_agent_side(current, AgentSide::launcher(shell), inspector);
            current = parent;
        }
        debug!(
            component = "ah-agents",
            operation = "command_placement",
            session_id = %self.session_id,
            pid,
            ppid,
            "an Agent Harbor launcher started the agent; it and its launchers are not commands"
        );
    }

    /// `key` launches the agent: it is not a command.
    fn release(&mut self, key: u64, reason: &'static str) {
        let Some(pid) = self.trees.get(&key).map(|tree| tree.pid) else {
            return;
        };
        self.forget(key);
        self.decided.push(Placement::Released { key, pid, reason });
    }

    /// Whether a process started by `ppid` is the recorded command: `ppid`
    /// is the agent's host, or the command supervisor the host started for
    /// the recording.
    fn is_recorded_command(&self, ppid: u32, inspector: &dyn ProcessInspector) -> bool {
        let Some(host) = self.agent_host_pid else {
            return false;
        };
        if ppid == host {
            return true;
        }
        let grandparent = self
            .parents
            .get(&ppid)
            .map(|(parent, _)| *parent)
            .or_else(|| inspector.get_process_info(ppid).ok().map(|info| info.ppid));
        grandparent == Some(host) && self.is_command_supervisor(ppid, inspector)
    }

    /// Whether `pid` is the recorder's command supervisor.
    fn is_command_supervisor(&self, pid: u32, inspector: &dyn ProcessInspector) -> bool {
        let Some(marker) = COMMAND_SUPERVISOR_ARGUMENT else {
            return false;
        };
        self.supervisors.contains(&pid)
            || inspector
                .get_process_info(pid)
                .is_ok_and(|info| info.cmdline.iter().any(|arg| arg == marker))
    }
}

/// The agent's commands from the command trace, as the recorder's
/// command-trace snapshot trigger and its `ah.command_exec` spans take them
/// ([`AgentCommands`]).
#[derive(Debug, Clone)]
pub enum AgentCommandEvent {
    /// One of the agent's commands started: its `CommandStart`, as the
    /// bridge converts it (or, for a command placed from its children's
    /// reports before its own, as the process inspector reads it). Its
    /// `execution_id` is the id its `Ended` or `Released` carries.
    Started(SessionEvent),
    /// One of the agent's commands ended: its `CommandEnd`.
    Ended(SessionEvent),
    /// A process announced as a command is not one after all — a launch
    /// wrapper the agent turned out to run under, or a forked subshell folded
    /// into its shell's command — and no `Ended` follows for it.
    Released {
        /// The `execution_id` its `Started` carried.
        execution_id: String,
        /// Its pid.
        pid: u32,
    },
}

/// The agent's commands, placed from the command-trace requests by the rule
/// the Anti-Halting Monitor uses ([`CommandPlacement`]): a session's recorder
/// takes a command-trace snapshot at each one's end and exports an
/// `ah.command_exec` span for it (`specs/AHR-Event-Fusion.md` § "How the shim
/// identifies top-level executions").
///
/// Requests must be observed in the order one consumer receives them; the
/// command-trace bridge feeds them from a task of their own
/// ([`super::CommandTraceBridgeConfig::with_agent_commands`]).
pub struct AgentCommands {
    placement: CommandPlacement,
}

impl AgentCommands {
    /// The commands of the agent whose recorded command `agent_host_pid` (the
    /// recorder) starts, or that the command supervisor it starts starts.
    #[must_use]
    pub fn new(agent_host_pid: u32, session_id: impl Into<String>) -> Self {
        Self {
            placement: CommandPlacement::new(Some(agent_host_pid), session_id),
        }
    }

    /// What one command-trace request says about the agent's commands.
    /// Unattributed messages (command id `0`) are neither placed nor paired,
    /// as the protocol requires (`ah_command_trace_proto::command_id_for_pid`).
    pub fn observe(
        &mut self,
        request: &Request,
        inspector: &dyn ProcessInspector,
    ) -> Vec<AgentCommandEvent> {
        match request {
            Request::CommandStart(start) if start.command_id != UNATTRIBUTED_COMMAND_ID => {
                self.started(start, inspector)
            }
            Request::CommandEnd(end) if end.command_id != UNATTRIBUTED_COMMAND_ID => {
                self.ended(end)
            }
            _ => Vec::new(),
        }
    }

    fn started(
        &mut self,
        start: &CommandStart,
        inspector: &dyn ProcessInspector,
    ) -> Vec<AgentCommandEvent> {
        let executable = String::from_utf8_lossy(&start.executable).into_owned();
        let args: Vec<String> =
            start.args.iter().map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
        let placements = self.placement.started(
            TracedStart {
                command_id: start.command_id,
                pid: start.pid,
                ppid: start.ppid,
                executable: &executable,
                args: &args,
                marks: StartMarks::read(&start.args, &start.env, start.ppid),
            },
            inspector,
        );
        let mut events = Vec::new();
        for placement in placements {
            match placement {
                Placement::Command {
                    key,
                    pid,
                    ppid,
                    executable,
                    args,
                    ..
                } => {
                    let event = if key == start.command_id {
                        super::convert_command_start(start)
                    } else {
                        // An ancestor placed from what the inspector read.
                        SessionEvent::CommandStart {
                            execution_id: key.to_string(),
                            executable,
                            args,
                            pid,
                            parent_pid: (ppid != 0).then_some(ppid),
                            cwd: None,
                            ts: chrono::Utc::now(),
                        }
                    };
                    events.push(AgentCommandEvent::Started(event));
                    // A command's subshells reported before it are folded
                    // into it: they were never commands of their own.
                    for (adopted, pid) in self.placement.adopt_into(key, |_| false) {
                        events.push(AgentCommandEvent::Released {
                            execution_id: adopted.to_string(),
                            pid,
                        });
                    }
                }
                Placement::Released { key, pid, .. } => {
                    events.push(AgentCommandEvent::Released {
                        execution_id: key.to_string(),
                        pid,
                    });
                }
                Placement::Restarted { .. } | Placement::Joined { .. } => {}
            }
        }
        events
    }

    fn ended(&mut self, end: &CommandEnd) -> Vec<AgentCommandEvent> {
        match self.placement.ended(end.command_id) {
            Some(_) => vec![AgentCommandEvent::Ended(super::convert_command_end(end))],
            None => Vec::new(),
        }
    }
}

/// The agent's commands as the recorder's snapshot trigger and command spans
/// take them, for each shape Agent Harbor launches an agent in. The trees are
/// the real ones (the command supervisor's re-exec argument, the stdin-prompt
/// wrapper's script and markers, the request-capture launcher's marker, the
/// Nix `makeWrapper` script and its `.ah-wrapped` binary); the process
/// inspector is a mock because the pids are made up, and it answers only for
/// processes a test says were never reported (or not yet).
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_command_trace_proto::{AGENT_LAUNCHED_BY_ENV, command_id_for_pid};
    use ah_proc_inspect::{MockProcessInspector, ProcessInfo};

    /// The recorder.
    const HOST: u32 = 1_000;
    /// The command supervisor the recorder starts the recorded command under.
    const SUPERVISOR: u32 = 1_001;
    const AH: &str = "/home/user/.cargo/bin/ah";

    struct Feed {
        commands: AgentCommands,
        inspector: MockProcessInspector,
        events: Vec<String>,
    }

    impl Feed {
        fn new() -> Self {
            Self {
                commands: AgentCommands::new(HOST, "ses_unit"),
                inspector: MockProcessInspector::new(),
                events: Vec::new(),
            }
        }

        /// The inspector knows `pid` (as a process whose start was not
        /// reported, or not yet).
        fn knows(&mut self, pid: u32, ppid: u32, exe: &str, argv: &[&str]) {
            let mut info = ProcessInfo::new(pid);
            info.ppid = ppid;
            info.exe = exe.into();
            info.cmdline = argv.iter().map(|arg| (*arg).to_owned()).collect();
            self.inspector.add_process(info);
        }

        fn start(&mut self, pid: u32, ppid: u32, exe: &str, argv: &[&str], env: &[String]) {
            let request = Request::CommandStart(CommandStart {
                command_id: command_id_for_pid(pid),
                pid,
                ppid,
                cwd: b"/work".to_vec(),
                executable: exe.as_bytes().to_vec(),
                args: argv.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
                env: env.iter().map(|entry| entry.as_bytes().to_vec()).collect(),
                start_time_ns: 0,
            });
            self.observe(&request);
        }

        fn end(&mut self, pid: u32) {
            let request = Request::CommandEnd(CommandEnd {
                command_id: command_id_for_pid(pid),
                exit_code: 0,
                signal: 0,
                end_time_ns: 0,
            });
            self.observe(&request);
        }

        fn observe(&mut self, request: &Request) {
            for event in self.commands.observe(request, &self.inspector) {
                self.events.push(match event {
                    AgentCommandEvent::Started(SessionEvent::CommandStart {
                        execution_id,
                        pid,
                        ..
                    }) => format!("start {execution_id} pid {pid}"),
                    AgentCommandEvent::Ended(SessionEvent::CommandEnd { execution_id, .. }) => {
                        format!("end {execution_id}")
                    }
                    AgentCommandEvent::Released { execution_id, .. } => {
                        format!("released {execution_id}")
                    }
                    other => panic!("not a command event: {other:?}"),
                });
            }
        }

        /// The recorder's command supervisor, re-executing `exe`.
        fn supervisor(&mut self, exe: &str, recorded: &[&str]) {
            let mut argv = vec![exe, ah_proc_contain::command_supervisor::ARGUMENT];
            argv.extend_from_slice(recorded);
            self.start(SUPERVISOR, HOST, exe, &argv, &[]);
        }
    }

    fn marked_by(pid: u32) -> String {
        format!("{AGENT_LAUNCHED_BY_ENV}={pid}")
    }

    /// `ah goose` with `--working-copy in-place` and no request capture
    /// executes Goose in place of itself, under the recorder's command
    /// supervisor. The supervisor is not the launcher, the recorded `ah` is
    /// not a command, and Goose's own exit takes nothing: only the shell
    /// Goose runs its tool command in is a command, and what that shell runs
    /// is part of it.
    #[test]
    fn an_ah_launched_agent_under_the_command_supervisor() {
        let mut feed = Feed::new();
        feed.supervisor(AH, &[AH, "goose", "run", "-t", "go"]);
        feed.start(10, SUPERVISOR, AH, &[AH, "goose", "run", "-t", "go"], &[]);
        let goose = "/nix/store/x-goose-1.50.1/bin/goose";
        feed.start(10, SUPERVISOR, goose, &[goose, "run", "-t", "go"], &[]);
        feed.start(11, 10, "/bin/bash", &["bash", "-c", "cat config.toml"], &[]);
        feed.start(12, 11, "/bin/cat", &["cat", "config.toml"], &[]);
        feed.start(13, 10, "/usr/bin/git", &["git", "status"], &[]);
        feed.end(12);
        feed.end(11);
        feed.end(13);
        feed.end(10);
        feed.end(SUPERVISOR);
        assert_eq!(feed.events, ["start 11 pid 11", "end 11"]);
    }

    /// The same tree with the reports out of order (each process reports on
    /// its own connection): the shell is heard of before Goose and the
    /// supervisor, which are placed from the process inspector.
    #[test]
    fn an_agent_under_the_supervisor_heard_of_after_its_command() {
        let mut feed = Feed::new();
        let goose = "/nix/store/x-goose-1.50.1/bin/goose";
        feed.knows(
            SUPERVISOR,
            HOST,
            AH,
            &[
                AH,
                ah_proc_contain::command_supervisor::ARGUMENT,
                AH,
                "goose",
            ],
        );
        feed.knows(10, SUPERVISOR, goose, &[goose, "run"]);
        feed.start(11, 10, "/bin/bash", &["bash", "-c", "ls"], &[]);
        feed.start(10, SUPERVISOR, goose, &[goose, "run"], &[]);
        feed.supervisor(AH, &[AH, "goose"]);
        feed.end(11);
        feed.end(10);
        assert_eq!(feed.events, ["start 11 pid 11", "end 11"]);
    }

    /// An agent recorded directly (`ah agent record -- claude …`): the
    /// supervisor's child is the agent itself, never one of its commands.
    #[test]
    fn an_agent_recorded_directly_under_the_supervisor() {
        let mut feed = Feed::new();
        let node = "/nix/store/x-nodejs/bin/node";
        feed.supervisor(AH, &["claude", "-p", "go"]);
        feed.start(20, SUPERVISOR, node, &["claude", "-p", "go"], &[]);
        feed.start(21, 20, "/bin/bash", &["bash", "-c", "make test"], &[]);
        feed.end(21);
        feed.end(20);
        assert_eq!(feed.events, ["start 21 pid 21", "end 21"]);
    }

    /// `ah claude` in print mode runs Claude Code under the `sh -c`
    /// stdin-prompt wrapper (`crate::prompt_stdin`), which `ah claude` marks
    /// as the agent's launch wrapper. The wrapper starts the agent in the
    /// background: its forked child reports itself with the wrapper's own
    /// command string first, which is not its own (it has not executed
    /// anything yet), then executes the agent the wrapper marked. Neither it,
    /// nor the wrapper, nor the `rm` its EXIT trap forks takes a snapshot; the
    /// agent's shell does.
    #[test]
    fn the_stdin_prompt_wrapper_is_not_a_command() {
        let mut feed = Feed::new();
        let node = "/nix/store/x-nodejs/bin/node";
        let wrapper = [
            "sh",
            "-c",
            crate::prompt_stdin::PROMPT_STDIN_WRAPPER_SCRIPT,
            "ah-prompt-stdin",
            "/tmp/prompt",
            "claude",
            "-p",
        ];
        feed.supervisor(AH, &[AH, "claude", "-p", "go"]);
        feed.start(30, SUPERVISOR, AH, &[AH, "claude", "-p", "go"], &[]);
        feed.start(31, 30, "/bin/sh", &wrapper, &[marked_by(30)]);
        // The wrapper's background job: forked, then executing the agent.
        feed.start(32, 31, "/bin/sh", &wrapper, &[marked_by(30)]);
        feed.start(32, 31, node, &["claude", "-p"], &[marked_by(31)]);
        feed.start(33, 32, "/bin/bash", &["bash", "-c", "make"], &[]);
        feed.end(33);
        feed.end(32);
        // The wrapper's EXIT trap forks `rm` the same way.
        feed.start(34, 31, "/bin/sh", &wrapper, &[marked_by(30)]);
        feed.start(34, 31, "/bin/rm", &["rm", "-f", "--", "/tmp/prompt"], &[]);
        feed.end(34);
        feed.end(31);
        feed.end(30);
        assert_eq!(feed.events, ["start 33 pid 33", "end 33"]);
    }

    /// The Nix-installed `ah` is a `makeWrapper` script, which runs
    /// `.ah-wrapped`: the recorded command reports itself as the script's
    /// shell, then as `.ah-wrapped` (named `ah` by `exec -a`), then as the
    /// agent it executes. The supervisor is that same `.ah-wrapped` re-run.
    /// None of them is a command, whatever its program is called.
    #[test]
    fn the_nix_wrapped_ah_is_not_a_command() {
        let mut feed = Feed::new();
        let script = "/nix/store/x-ah/bin/ah";
        let wrapped = "/nix/store/x-ah/bin/.ah-wrapped";
        let goose = "/nix/store/x-goose/bin/goose";
        feed.supervisor(wrapped, &[script, "goose", "run"]);
        feed.start(
            40,
            SUPERVISOR,
            "/nix/store/x-bash/bin/bash",
            &["bash", "-e", script, "goose", "run"],
            &[],
        );
        feed.start(40, SUPERVISOR, wrapped, &["ah", "goose", "run"], &[]);
        feed.start(40, SUPERVISOR, goose, &[goose, "run"], &[]);
        feed.start(41, 40, "/bin/bash", &["bash", "-c", "pytest -q"], &[]);
        feed.end(41);
        feed.end(40);
        assert_eq!(feed.events, ["start 41 pid 41", "end 41"]);
    }

    /// With request capture, `ah claude` under the supervisor starts the
    /// capture launcher (`llm-api-proxy raw-tls-mitm-launch`), marked as the
    /// agent's launch wrapper, and the launcher starts the agent, marked by
    /// it. The launcher is not the agent and not a command.
    #[test]
    fn the_capture_wrapper_under_the_supervisor_is_not_a_command() {
        let mut feed = Feed::new();
        let proxy = "/nix/store/x-ah/bin/llm-api-proxy";
        let node = "/nix/store/x-nodejs/bin/node";
        feed.supervisor(AH, &[AH, "claude", "-p", "go"]);
        feed.start(50, SUPERVISOR, AH, &[AH, "claude", "-p", "go"], &[]);
        feed.start(
            51,
            50,
            proxy,
            &[proxy, "raw-tls-mitm-launch", "--", "claude", "-p", "go"],
            &[marked_by(50)],
        );
        feed.start(52, 51, node, &["claude", "-p", "go"], &[marked_by(51)]);
        feed.start(53, 52, "/bin/bash", &["bash", "-c", "cargo test"], &[]);
        feed.end(53);
        feed.end(52);
        feed.end(51);
        feed.end(50);
        assert_eq!(feed.events, ["start 53 pid 53", "end 53"]);
    }

    /// The passthrough recorder starts the recorded command itself (no
    /// supervisor): `ah agent record --passthrough -- ah claude …`, as the
    /// REST executor launches every session.
    #[test]
    fn an_ah_launched_agent_recorded_without_the_supervisor() {
        let mut feed = Feed::new();
        let node = "/nix/store/x-nodejs/bin/node";
        feed.start(60, HOST, AH, &[AH, "claude", "--no-record"], &[]);
        feed.start(61, 60, node, &["claude"], &[marked_by(60)]);
        feed.start(62, 61, "/bin/sh", &["sh", "-c", "echo hi > file"], &[]);
        feed.end(62);
        feed.end(61);
        feed.end(60);
        assert_eq!(feed.events, ["start 62 pid 62", "end 62"]);
    }

    /// What the agent runs for itself is not a command: an environment probe
    /// and Agent Harbor's own snapshot hook take no snapshot; nor does a shell
    /// outside the agent's tree, or an unattributed report.
    #[test]
    fn internal_shells_and_strangers_are_not_commands() {
        let mut feed = Feed::new();
        let goose = "/nix/store/x-goose/bin/goose";
        feed.start(70, HOST, goose, &[goose, "run"], &[]);
        feed.start(71, 70, "/bin/bash", &["bash", "-c", "env"], &[]);
        feed.start(
            72,
            70,
            "/bin/sh",
            &["sh", "-c", "ah agent fs snapshot --provider auto"],
            &[],
        );
        // A Nix-installed `ah` names its hooks by `current_exe()`, which is
        // `makeWrapper`'s `.ah-wrapped`.
        feed.start(
            74,
            70,
            "/bin/sh",
            &[
                "sh",
                "-c",
                "/nix/store/x-ah/bin/.ah-wrapped agent fs snapshot --provider auto",
            ],
            &[],
        );
        feed.start(
            75,
            70,
            "/bin/sh",
            &[
                "sh",
                "-c",
                "/nix/store/x-ah/bin/.ah-wrapped agent notification-hook --event pre-tool-use",
            ],
            &[],
        );
        feed.knows(80, 1, "/usr/bin/cron", &["cron"]);
        feed.start(81, 80, "/bin/sh", &["sh", "-c", "backup"], &[]);
        feed.observe(&Request::CommandStart(CommandStart {
            command_id: UNATTRIBUTED_COMMAND_ID,
            pid: 73,
            ppid: 70,
            cwd: Vec::new(),
            executable: b"/bin/bash".to_vec(),
            args: vec![b"bash".to_vec(), b"-c".to_vec(), b"ls".to_vec()],
            env: Vec::new(),
            start_time_ns: 0,
        }));
        for pid in [71, 72, 74, 75, 81, 70] {
            feed.end(pid);
        }
        assert!(feed.events.is_empty(), "{:?}", feed.events);
    }

    /// A shell's forked subshell can be heard of before the shell: the shell
    /// is placed from the inspector as the command, the subshell joins it,
    /// and the shell's own late start is the same command (one snapshot, one
    /// span).
    #[test]
    fn a_subshell_heard_of_first_joins_its_shells_command() {
        let mut feed = Feed::new();
        let goose = "/nix/store/x-goose/bin/goose";
        feed.start(90, HOST, goose, &[goose, "run"], &[]);
        feed.knows(91, 90, "/bin/bash", &["bash", "-c", "a | b"]);
        feed.start(92, 91, "/bin/bash", &["bash", "-c", "a | b"], &[]);
        feed.start(91, 90, "/bin/bash", &["bash", "-c", "a | b"], &[]);
        feed.end(92);
        feed.end(91);
        assert_eq!(feed.events, ["start 91 pid 91", "end 91"]);
    }

    /// The stdin-prompt wrapper is reported twice — by `ah`'s spawn
    /// hook, with the program as `ah` named it (`sh`), and by its own shim,
    /// with its resolved image (`current_exe()`) — each on its own
    /// connection, so in either order. When `ah`'s report is placed last, the
    /// wrapper's forks (which report the resolved image) no longer match its
    /// fingerprint: the background-job fork is announced as a command and then
    /// released, and the EXIT trap's `rm` takes a snapshot and gets a span.
    #[test]
    fn the_stdin_prompt_wrapper_reported_by_its_spawner_last() {
        let mut feed = Feed::new();
        let node = "/nix/store/x-nodejs/bin/node";
        let bash = "/nix/store/x-bash/bin/bash";
        let wrapper = [
            "sh",
            "-c",
            crate::prompt_stdin::PROMPT_STDIN_WRAPPER_SCRIPT,
            "ah-prompt-stdin",
            "/tmp/prompt",
            "claude",
            "-p",
        ];
        feed.supervisor(AH, &[AH, "claude", "-p", "go"]);
        feed.start(30, SUPERVISOR, AH, &[AH, "claude", "-p", "go"], &[]);
        // The wrapper's self-report first, then `ah`'s spawn-time report.
        feed.start(31, 30, bash, &wrapper, &[marked_by(30)]);
        feed.start(31, 30, "sh", &wrapper, &[marked_by(30)]);
        feed.start(32, 31, bash, &wrapper, &[marked_by(30)]);
        feed.start(32, 31, node, &["claude", "-p"], &[marked_by(31)]);
        feed.start(33, 32, "/bin/bash", &["bash", "-c", "make"], &[]);
        feed.end(33);
        feed.end(32);
        feed.start(34, 31, bash, &wrapper, &[marked_by(30)]);
        feed.start(34, 31, "/bin/rm", &["rm", "-f", "--", "/tmp/prompt"], &[]);
        feed.end(34);
        feed.end(31);
        feed.end(30);
        assert_eq!(feed.events, ["start 33 pid 33", "end 33"]);
    }
}
