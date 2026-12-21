// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Background process manager for tracking and managing interactive processes.
//!
//! This module provides the [`BackgroundProcessManager`] type which maintains
//! a registry of processes that have been moved to the background. It handles
//! process lifecycle management including registration, lookup, and automatic
//! expiration of stale processes.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                    BackgroundProcessManager                          │
//! │                                                                      │
//! │  ┌─────────────────────────────────────────────────────────────┐   │
//! │  │  processes: HashMap<Uuid, BackgroundProcess>                  │   │
//! │  │                                                               │   │
//! │  │  ┌─────────┐  ┌─────────┐  ┌─────────┐  ┌─────────┐        │   │
//! │  │  │ UUID-1  │  │ UUID-2  │  │ UUID-3  │  │ UUID-n  │        │   │
//! │  │  │ npm     │  │ ssh     │  │ gpg     │  │  ...    │        │   │
//! │  │  │ Running │  │ Waiting │  │ Waiting │  │         │        │   │
//! │  │  └─────────┘  └─────────┘  └─────────┘  └─────────┘        │   │
//! │  └─────────────────────────────────────────────────────────────┘   │
//! │                                                                      │
//! │  Operations:                                                         │
//! │  - register(pid, name) -> Uuid                                       │
//! │  - get(id) -> Option<&BackgroundProcess>                            │
//! │  - list() -> Vec<&BackgroundProcess>                                │
//! │  - remove(id) -> Option<BackgroundProcess>                          │
//! │  - cleanup_expired() -> Vec<BackgroundProcess>                      │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```
//! use ah_background_proc::{BackgroundProcessManager, ManagerConfig};
//!
//! // Create a manager with default configuration
//! let mut manager = BackgroundProcessManager::new(ManagerConfig::default());
//!
//! // Register a new background process
//! let id = manager.register(12345, "npm install".to_string());
//!
//! // Later, retrieve the process
//! if let Some(process) = manager.get(id) {
//!     println!("Process {} is {:?}", process.name, process.status);
//! }
//!
//! // Clean up expired processes periodically
//! let expired = manager.cleanup_expired();
//! println!("Cleaned up {} expired processes", expired.len());
//! ```

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

use crate::process::{BackgroundProcess, ProcessStatus};
use crate::snapshot::PtySnapshot;

#[cfg(unix)]
use crate::agent_owned::AgentOwned;
#[cfg(unix)]
use crate::containment::TreeContainment;
#[cfg(unix)]
use crate::handover::{
    FALLBACK_REASON, HandoverError, HandoverItem, HandoverObserver, HandoverTransition,
    LAST_OUTPUT_LINES,
};
#[cfg(unix)]
use crate::keys::KeySequence;
#[cfg(unix)]
use crate::pty_screen::TerminalSession;
#[cfg(unix)]
use crate::taken_over::TakenOver;

/// Default timeout for background processes: 5 minutes.
///
/// Processes that exceed this timeout without activity are considered
/// expired and eligible for cleanup.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Maximum number of processes that can be tracked simultaneously.
///
/// This limit prevents unbounded memory growth from leaked process registrations.
pub const DEFAULT_MAX_PROCESSES: usize = 100;

/// Configuration for the background process manager.
///
/// This allows customization of timeouts, limits, and other manager behavior.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagerConfig {
    /// Default timeout for new processes.
    ///
    /// Processes that exceed this duration without activity are considered
    /// expired and will be removed during cleanup.
    #[serde(with = "duration_serde")]
    pub default_timeout: Duration,

    /// Maximum number of processes that can be tracked.
    ///
    /// Once this limit is reached, new registrations will fail or
    /// force cleanup of the oldest processes.
    pub max_processes: usize,

    /// Whether to automatically remove terminated processes during cleanup.
    ///
    /// If true, processes with `Terminated` status will be removed
    /// along with expired processes.
    pub auto_remove_terminated: bool,

    /// Whether interactive background management is enabled
    /// (`[anti_halting.interactive_background] enabled`). When false,
    /// [`BackgroundProcessManager::take_over`] refuses to take a command over.
    /// Defaults to `true` when absent from a serialized configuration that
    /// predates it.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,

    /// Whether the agent-visible `[AH-ANTI-HALT]` block shows recommended
    /// non-interactive alternatives
    /// (`[anti_halting.interactive_background] show_alternatives`).
    #[serde(default = "enabled_by_default")]
    pub show_alternatives: bool,
}

/// The serde default of [`ManagerConfig`]'s boolean switches.
fn enabled_by_default() -> bool {
    true
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            default_timeout: DEFAULT_TIMEOUT,
            max_processes: DEFAULT_MAX_PROCESSES,
            auto_remove_terminated: true,
            enabled: true,
            show_alternatives: true,
        }
    }
}

impl ManagerConfig {
    /// Create a new configuration with the specified timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = timeout;
        self
    }

    /// Create a new configuration with the specified process limit.
    #[must_use]
    pub fn with_max_processes(mut self, max: usize) -> Self {
        self.max_processes = max;
        self
    }

    /// Set whether terminated processes are auto-removed during cleanup.
    #[must_use]
    pub fn with_auto_remove_terminated(mut self, auto_remove: bool) -> Self {
        self.auto_remove_terminated = auto_remove;
        self
    }

    /// Set whether interactive background management is enabled.
    #[must_use]
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Set whether the `[AH-ANTI-HALT]` block shows recommended alternatives.
    #[must_use]
    pub fn with_show_alternatives(mut self, show: bool) -> Self {
        self.show_alternatives = show;
        self
    }
}

/// Custom serialization for Duration (as seconds).
mod duration_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        duration.as_secs_f64().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs = f64::deserialize(deserializer)?;
        Ok(Duration::from_secs_f64(secs))
    }
}

/// Manager for tracking background processes.
///
/// The manager maintains a registry of processes that have been moved to
/// the background, typically because they are waiting for user input or
/// are long-running tasks that should be monitored asynchronously.
///
/// Each process is assigned a unique UUID when registered, which can be
/// used to retrieve, update, or remove the process later.
#[derive(Debug)]
pub struct BackgroundProcessManager {
    /// Registered processes, keyed by their unique ID.
    processes: HashMap<Uuid, BackgroundProcess>,

    /// The containment and terminal of each **taken-over** process
    /// (`auto_background`), keyed by the same id as `processes`. A registry
    /// entry may exist without a taken-over entry (a plain registration); a
    /// taken-over entry always has a matching registry entry.
    #[cfg(unix)]
    taken_over: HashMap<Uuid, TakenOver>,

    /// The tree of each command **the agent backgrounded itself**
    /// ([`Self::register_agent_backgrounded`]), keyed by the same id as
    /// `processes`. Such a command is registered, never taken over: its tree
    /// is held where it stands, it has no deadline, and it is terminated only
    /// by `kill` or session end (`specs/Agent-Anti-Halting.md` § "A command
    /// the agent backgrounded itself").
    #[cfg(unix)]
    agent_owned: HashMap<Uuid, AgentOwned>,

    /// The session's crash-recovery lease, when the owner gave the manager
    /// one ([`Self::with_lease`]). Every taken-over root and every member the
    /// walker observes is recorded in it, and it is released only once
    /// [`Self::terminate_all`] has proven the trees dead — so an Agent Harbor
    /// killed with `SIGKILL` leaves a restarted one everything it needs to
    /// find and reap them (`specs/Agent-Anti-Halting.md` § "Cleanup Safety
    /// Guarantees" item 3).
    #[cfg(unix)]
    lease: Option<crate::lease::LeaseJournal>,

    /// The owner's hook on hand-over transitions
    /// ([`Self::set_handover_observer`]).
    #[cfg(unix)]
    handover_observer: ObserverSlot,

    /// The millisecond the latest hand-over was recorded at, so the next one
    /// is recorded later and no two items of the session share an id
    /// ([`crate::handover::next_handover_ms`]).
    #[cfg(unix)]
    last_handover_ms: Option<u64>,

    /// Whether the owner reports each taken-over command's exit
    /// ([`Self::with_exit_reports`], [`Self::record_exit`]).
    #[cfg(unix)]
    exit_reports: bool,

    /// The session this manager belongs to ([`Self::with_session_id`]), which
    /// an item the watchdog opens itself names (the fallback routing).
    #[cfg_attr(not(unix), allow(dead_code))]
    session_id: String,

    /// Manager configuration.
    config: ManagerConfig,
}

/// The installed [`HandoverObserver`](crate::handover::HandoverObserver), if
/// any; a closure has no `Debug`, so this says only whether there is one.
#[cfg(unix)]
#[derive(Default)]
struct ObserverSlot(Option<crate::handover::HandoverObserver>);

#[cfg(unix)]
impl std::fmt::Debug for ObserverSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(<observer>)"
        } else {
            "None"
        })
    }
}

impl Default for BackgroundProcessManager {
    fn default() -> Self {
        Self::new(ManagerConfig::default())
    }
}

/// Why [`BackgroundProcessManager::take_over`] refused to take a command over.
#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
pub enum TakeoverError {
    /// `[anti_halting.interactive_background] enabled = false`.
    #[error("interactive background management is disabled")]
    Disabled,
    /// At the configured `max_concurrent` taken-over processes.
    #[error("already managing the maximum of {max} background processes")]
    AtCapacity {
        /// The configured limit.
        max: usize,
    },
    /// The process tree could not be contained (gone, or not a legal root).
    #[error(transparent)]
    Containment(#[from] crate::containment::ContainmentError),
}

/// Ownership of a tree reserved by
/// [`BackgroundProcessManager::prepare_take_over`] and not yet adopted.
///
/// Holding one means the tree is **contained**: dropping it without adopting
/// it releases the containment handle (which terminates nothing on its own),
/// so a caller that cannot go through with the takeover must either adopt it
/// or terminate the tree itself.
#[cfg(unix)]
#[derive(Debug)]
pub struct PreparedTakeover {
    root_pid: u32,
    entry: TakenOver,
}

#[cfg(unix)]
impl PreparedTakeover {
    /// The pid the reserved tree is rooted at.
    #[must_use]
    pub fn root_pid(&self) -> u32 {
        self.root_pid
    }

    /// The kernel-side container the reservation already put the tree in, if
    /// its tier has one — the same directory
    /// [`Self::release`] undoes and
    /// [`BackgroundProcessManager::adopt_prepared`] would record in the
    /// lease. See
    /// [`TreeContainment::cgroup_dir`](crate::TreeContainment::cgroup_dir).
    #[must_use]
    pub fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
        self.entry.containment.cgroup_dir()
    }

    /// Terminate the reserved tree instead of adopting it (the takeover could
    /// not be completed after all). Returns the pids still alive afterwards.
    #[must_use]
    pub fn terminate(self) -> Vec<u32> {
        self.entry.terminate()
    }

    /// Give the reserved tree back **alive**: the takeover never reached the
    /// agent, so the command is still the agent's and must not be killed.
    ///
    /// This is not the same as dropping the reservation. On Linux
    /// [`BackgroundProcessManager::prepare_take_over`] has already moved the
    /// whole tree into a cgroup of Agent Harbor's making, and a dropped
    /// handle leaves it there: the command keeps a placement it never asked
    /// for, and the directory — which no lease names, because the takeover
    /// was never adopted — is left behind for the session's lifetime once
    /// the tree finally exits. Releasing moves the tree back where it came
    /// from and removes the directory.
    pub fn release(self) {
        self.entry.release();
    }
}

/// Why an interaction with a taken-over process failed.
#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
pub enum InteractError {
    /// No taken-over process has this id.
    #[error("no taken-over background process with id {0}")]
    NotFound(Uuid),
    /// No background process of this session has this id (or prefix).
    #[error("no background process of this session has the id {0:?}")]
    Unknown(String),
    /// The id is a prefix of more than one background process.
    #[error("{0:?} is a prefix of more than one background process of this session")]
    AmbiguousId(String),
    /// The process was taken over without an interactive terminal, so it has
    /// no PTY to snapshot or send keys to.
    #[error("background process {0} has no interactive terminal")]
    NoTerminal(Uuid),
    /// The agent backgrounded the process itself and it has neither a
    /// terminal nor an output file to show.
    #[error("background process {0} has neither a terminal nor an output file to show")]
    NoView(Uuid),
    /// No member of the process's tree is running any more: its pid, if it is
    /// in use, names another process.
    #[error("background process {0} has ended")]
    Ended(Uuid),
    /// Writing to the terminal failed.
    #[error("terminal I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl BackgroundProcessManager {
    /// Create a new background process manager with the given configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration options for the manager
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::{BackgroundProcessManager, ManagerConfig};
    /// use std::time::Duration;
    ///
    /// let config = ManagerConfig::default()
    ///     .with_timeout(Duration::from_secs(600))
    ///     .with_max_processes(50);
    ///
    /// let manager = BackgroundProcessManager::new(config);
    /// ```
    #[must_use]
    pub fn new(config: ManagerConfig) -> Self {
        Self {
            processes: HashMap::new(),
            #[cfg(unix)]
            taken_over: HashMap::new(),
            #[cfg(unix)]
            agent_owned: HashMap::new(),
            #[cfg(unix)]
            lease: None,
            #[cfg(unix)]
            handover_observer: ObserverSlot::default(),
            #[cfg(unix)]
            last_handover_ms: None,
            #[cfg(unix)]
            exit_reports: false,
            session_id: String::new(),
            config,
        }
    }

    /// Name the session this manager belongs to. An item the watchdog opens
    /// itself, when the agent did not hand a command over (the fallback
    /// routing, `specs/Agent-Anti-Halting.md` § "Handing a command to a
    /// person"), carries it as [`HandoverItem::session_id`]; an item the
    /// agent opens carries the session [`Self::ask_user`] is given.
    #[must_use]
    pub fn with_session_id(mut self, session_id: &str) -> Self {
        self.session_id = session_id.trim().to_string();
        self
    }

    /// Record this manager's taken-over trees in `lease`, the session's
    /// crash-recovery journal.
    ///
    /// Without one the manager still terminates everything it owns at session
    /// end; what is lost is recovery from a *crash*, where no teardown runs
    /// at all.
    #[cfg(unix)]
    #[must_use]
    pub fn with_lease(mut self, lease: crate::lease::LeaseJournal) -> Self {
        self.lease = Some(lease);
        self
    }

    /// The session's crash-recovery lease, if one was installed.
    #[cfg(unix)]
    #[must_use]
    pub fn lease(&self) -> Option<&crate::lease::LeaseJournal> {
        self.lease.as_ref()
    }

    /// Register a new background process.
    ///
    /// The process is assigned a unique UUID and added to the registry
    /// with `Running` status. The default timeout from the manager
    /// configuration is applied.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID
    /// * `name` - Human-readable name or command description
    ///
    /// # Returns
    ///
    /// The UUID assigned to the registered process.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::BackgroundProcessManager;
    ///
    /// let mut manager = BackgroundProcessManager::default();
    /// let id = manager.register(12345, "npm install".to_string());
    /// assert!(manager.get(id).is_some());
    /// ```
    pub fn register(&mut self, pid: u32, name: String) -> Uuid {
        self.register_as(pid, name, "")
    }

    /// [`Self::register`] with the id the agent knows the process by (see
    /// [`BackgroundProcess::command_id`]); an empty one falls back to the
    /// assigned UUID's text.
    pub fn register_as(&mut self, pid: u32, name: String, command_id: &str) -> Uuid {
        let process =
            BackgroundProcess::with_command_id(pid, name, self.config.default_timeout, command_id);
        let id = process.id;
        self.processes.insert(id, process);
        id
    }

    /// Register a command **the agent put in the background itself**, under
    /// the id the agent's session knows it by (`specs/Agent-Anti-Halting.md`
    /// § "A command the agent backgrounded itself").
    ///
    /// Nothing about the command changes: its tree is held where it stands
    /// ([`TreeContainment::attach`], identity-pinned, no cgroup), it gets no
    /// auto-termination deadline and does not count toward `max_concurrent`.
    /// `start` is the process's start ([`crate::host_process`]) as read when
    /// the command was first seen: a pid that names another process now is
    /// refused, never adopted. `output_file` is the file the agent said its
    /// standard output is written to; `pty-snapshot` shows its tail.
    ///
    /// A command already registered or taken over, by `command_id` or by its
    /// root pid while that pid still names it, is not registered twice: its
    /// existing id is returned and nothing changes.
    ///
    /// # Errors
    ///
    /// [`crate::ContainmentError`] when `pid` names no running process (or a
    /// zombie), another process than the one that started at `start`, or is
    /// not a legal root, or when the session already holds the most such
    /// commands (256); nothing is registered then.
    #[cfg(unix)]
    pub fn register_agent_backgrounded(
        &mut self,
        pid: u32,
        start: u64,
        name: String,
        command_id: &str,
        output_file: Option<&std::path::Path>,
    ) -> Result<Uuid, crate::containment::ContainmentError> {
        if let Some(existing) = self.registered_as(pid, command_id) {
            return Ok(existing);
        }
        if self.agent_owned.len() >= crate::agent_owned::MAX_AGENT_OWNED {
            // Entries whose trees ended since the last tick do not count.
            self.end_agent_owned_that_ended();
        }
        if self.agent_owned.len() >= crate::agent_owned::MAX_AGENT_OWNED {
            return Err(crate::containment::ContainmentError::Attach {
                pid,
                reason: format!(
                    "the session already holds {} commands its agent backgrounded",
                    crate::agent_owned::MAX_AGENT_OWNED
                ),
            });
        }
        let entry = AgentOwned::attach(pid, start, output_file)?;
        // It has no deadline: the watchdog skips agent-owned entries
        // (`cleanup_expired`) and list-background reports none. Its
        // `deadline_suspended` stays false: that flag means "with a person".
        let process =
            BackgroundProcess::with_command_id(pid, name, self.config.default_timeout, command_id);
        let id = process.id;
        let identities = Self::identities_in(&entry.containment);
        self.processes.insert(id, process);
        self.agent_owned.insert(id, entry);
        // Teardown after a crash reaps it through the lease, as it reaps a
        // taken-over tree.
        if let Some(lease) = self.lease.as_mut() {
            lease.track(identities);
        }
        Ok(id)
    }

    /// The entry a registration of `pid` as `command_id` would duplicate: one
    /// with that command id, or a taken-over or agent-owned tree whose root is
    /// `pid` and still names the process it was registered as.
    #[cfg(unix)]
    fn registered_as(&self, pid: u32, command_id: &str) -> Option<Uuid> {
        let command_id = command_id.trim();
        if !command_id.is_empty() {
            if let Some((key, _)) =
                self.processes.iter().find(|(_, process)| process.command_id == command_id)
            {
                return Some(*key);
            }
        }
        // `members()` leads with the root only while its identity holds.
        let rooted_at_pid = |containment: &TreeContainment| {
            containment.root_pid() == pid && containment.members().first() == Some(&pid)
        };
        self.taken_over
            .iter()
            .find(|(_, entry)| rooted_at_pid(&entry.containment))
            .map(|(key, _)| *key)
            .or_else(|| {
                self.agent_owned
                    .iter()
                    .find(|(_, entry)| rooted_at_pid(&entry.containment))
                    .map(|(key, _)| *key)
            })
    }

    /// Whether `id` names a command the agent backgrounded itself.
    #[cfg(unix)]
    #[must_use]
    pub fn is_agent_owned(&self, id: Uuid) -> bool {
        self.agent_owned.contains_key(&id)
    }

    /// How many commands the agent backgrounded itself are registered.
    #[cfg(unix)]
    #[must_use]
    pub fn agent_owned_count(&self) -> usize {
        self.agent_owned.len()
    }

    /// Resolve the id a caller typed — the command id the `[AH-ANTI-HALT]`
    /// block printed, the registry UUID, or a unique prefix of either — to
    /// the registry key.
    ///
    /// A prefix is accepted the way the rest of the CLI accepts one for a
    /// session id (`specs/CLI/session.md` § "Session id prefixes"), and is
    /// refused when it matches more than one process: a snapshot of the wrong
    /// process is confusing, but keys or a kill sent to the wrong one are
    /// destructive.
    ///
    /// # Errors
    ///
    /// [`InteractError::Unknown`] when nothing matches,
    /// [`InteractError::AmbiguousId`] when more than one does.
    #[cfg(unix)]
    pub fn resolve(&self, id: &str) -> Result<Uuid, InteractError> {
        let id = id.trim();
        if id.is_empty() {
            return Err(InteractError::Unknown(String::new()));
        }
        // An exact id wins over any prefix match, so a command id that
        // happens to be a prefix of another is still reachable.
        for (key, process) in &self.processes {
            if process.command_id == id || process.id.to_string() == id {
                return Ok(*key);
            }
        }
        let mut matches = self.processes.iter().filter(|(key, process)| {
            process.command_id.starts_with(id) || key.to_string().starts_with(id)
        });
        if let Some((key, _)) = matches.next() {
            if matches.next().is_some() {
                return Err(InteractError::AmbiguousId(id.to_string()));
            }
            return Ok(*key);
        }
        // Fallback: allow addressing a subprocess by its OS PID when no
        // command id or UUID matches.
        if let Ok(pid) = id.parse::<u32>() {
            let mut pid_matches = self.processes.iter().filter(|(_, process)| process.pid == pid);
            if let Some((key, _)) = pid_matches.next() {
                if pid_matches.next().is_some() {
                    return Err(InteractError::AmbiguousId(id.to_string()));
                }
                return Ok(*key);
            }
        }
        Err(InteractError::Unknown(id.to_string()))
    }

    /// Register a new background process with a custom timeout.
    ///
    /// This is similar to `register` but allows specifying a timeout
    /// that differs from the manager's default.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID
    /// * `name` - Human-readable name or command description
    /// * `timeout` - Custom timeout for this process
    ///
    /// # Returns
    ///
    /// The UUID assigned to the registered process.
    pub fn register_with_timeout(&mut self, pid: u32, name: String, timeout: Duration) -> Uuid {
        let process = BackgroundProcess::new(pid, name, timeout);
        let id = process.id;
        self.processes.insert(id, process);
        id
    }

    /// Get a reference to a registered process by ID.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to retrieve
    ///
    /// # Returns
    ///
    /// A reference to the process if found, or `None` if not registered.
    #[must_use]
    pub fn get(&self, id: Uuid) -> Option<&BackgroundProcess> {
        self.processes.get(&id)
    }

    /// Whether the tracked process currently has a live attachable terminal.
    #[cfg(unix)]
    #[must_use]
    pub fn has_terminal(&self, id: Uuid) -> bool {
        self.taken_over
            .get(&id)
            .and_then(|entry| entry.terminal.as_ref())
            .is_some_and(|terminal| terminal.is_terminal())
    }

    /// Whether the tracked process currently has a live attachable terminal.
    #[cfg(not(unix))]
    #[must_use]
    pub fn has_terminal(&self, _id: Uuid) -> bool {
        false
    }

    /// Get a mutable reference to a registered process by ID.
    ///
    /// This allows updating the process status, snapshot, or other fields.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to retrieve
    ///
    /// # Returns
    ///
    /// A mutable reference to the process if found, or `None` if not registered.
    pub fn get_mut(&mut self, id: Uuid) -> Option<&mut BackgroundProcess> {
        self.processes.get_mut(&id)
    }

    /// List all registered processes.
    ///
    /// The returned vector contains references to all processes currently
    /// tracked by the manager, in no particular order.
    ///
    /// # Returns
    ///
    /// A vector of references to all registered processes.
    #[must_use]
    pub fn list(&self) -> Vec<&BackgroundProcess> {
        self.processes.values().collect()
    }

    /// List all processes that are waiting for input.
    ///
    /// This is a convenience method for finding processes that need
    /// user interaction.
    #[must_use]
    pub fn list_waiting_for_input(&self) -> Vec<&BackgroundProcess> {
        self.processes
            .values()
            .filter(|p| matches!(p.status, ProcessStatus::WaitingForInput))
            .collect()
    }

    /// List all active (non-terminated) processes.
    #[must_use]
    pub fn list_active(&self) -> Vec<&BackgroundProcess> {
        self.processes.values().filter(|p| p.status.is_active()).collect()
    }

    /// Remove a process from the registry by ID.
    ///
    /// A **taken-over** process is never merely forgotten: Agent Harbor is the
    /// sole owner of its tree (the agent was told the command ended), so
    /// removing it terminates the tree through its containment handle first,
    /// exactly as [`Self::kill_taken_over`] does. Removing it from the map alone
    /// would leave a tree that neither [`Self::cleanup_expired`] (which walks
    /// the registry) nor the agent would ever end.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to remove
    ///
    /// # Returns
    ///
    /// The removed process if found, or `None` if not registered.
    pub fn remove(&mut self, id: Uuid) -> Option<BackgroundProcess> {
        #[cfg(unix)]
        if let Some(mut taken) = self.taken_over.remove(&id) {
            self.close_if_with_person(id, &mut taken);
            let root = taken.containment.root_pid();
            let survivors = taken.terminate();
            if !survivors.is_empty() {
                tracing::warn!(
                    component = "ah-background-proc",
                    operation = "remove",
                    pid = root,
                    ?survivors,
                    "a removed taken-over tree had survivors after the termination sequence"
                );
            }
        }
        // A command the agent backgrounded itself is the agent's: removing its
        // registration leaves it running.
        #[cfg(unix)]
        self.agent_owned.remove(&id);
        self.processes.remove(&id)
    }

    /// Clean up expired processes.
    ///
    /// This removes all processes that have exceeded their timeout duration.
    /// If `auto_remove_terminated` is enabled in the configuration, terminated
    /// processes are also removed.
    ///
    /// A taken-over command on a pseudo-terminal that a person could answer
    /// is handed to a person instead of being removed (the fallback routing,
    /// reported to the observer, not in the returned list): one showing a
    /// secret prompt, and one whose deadline came with no agent action in
    /// its current window.
    ///
    /// This method should be called periodically (e.g., on a timer or before
    /// listing processes) to prevent unbounded memory growth.
    ///
    /// # Returns
    ///
    /// A vector of all processes that were removed.
    pub fn cleanup_expired(&mut self) -> Vec<BackgroundProcess> {
        // The monitor's sampling tick is this manager's watchdog, so it is
        // also where the lease learns about descendants that appeared since
        // the takeover.
        #[cfg(unix)]
        self.refresh_lease_members();
        // A command that ended while with a person closes its inbox item
        // here, and is reported through the observer rather than in the
        // returned list, which is what the deadline removed.
        #[cfg(unix)]
        self.close_ended_with_person();
        // A command a person could answer is handed to them instead of being
        // terminated below: one showing a secret prompt, and one whose
        // deadline has come with no agent action since its timer last
        // started (the fallback routing).
        #[cfg(unix)]
        self.route_to_a_person();
        // A command the agent backgrounded itself is never expired; its entry
        // ends once no member of its tree runs.
        #[cfg(unix)]
        self.end_agent_owned_that_ended();
        let expired_ids: Vec<Uuid> = self
            .processes
            .iter()
            .filter(|(id, _)| !self.is_agent_owned_key(id))
            .filter(|(_, p)| {
                p.is_expired() || (self.config.auto_remove_terminated && p.status.is_terminated())
            })
            .map(|(id, _)| *id)
            .collect();

        let mut removed = Vec::new();
        for id in expired_ids {
            // A taken-over process is Agent Harbor's sole responsibility: its
            // whole tree is terminated through the containment handle (the
            // SIGSTOP → SIGTERM → SIGKILL sequence, reaching setsid()
            // grandchildren), not merely dropped from the map
            // (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees"
            // item 4).
            #[cfg(unix)]
            if let Some(taken) = self.taken_over.remove(&id) {
                let root = taken.containment.root_pid();
                let survivors = taken.terminate();
                if survivors.is_empty() {
                    tracing::info!(
                        component = "ah-background-proc",
                        operation = "cleanup_expired",
                        pid = root,
                        "auto-terminated an expired taken-over background process tree"
                    );
                } else {
                    tracing::warn!(
                        component = "ah-background-proc",
                        operation = "cleanup_expired",
                        pid = root,
                        ?survivors,
                        "expired taken-over tree had survivors after the termination sequence"
                    );
                }
            }
            if let Some(process) = self.processes.remove(&id) {
                removed.push(process);
            }
        }

        removed
    }

    /// Returns the number of registered processes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.processes.len()
    }

    /// Returns `true` if no processes are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Check if the manager has reached its process limit.
    ///
    /// If this returns `true`, consider calling `cleanup_expired` before
    /// registering new processes. A command the agent backgrounded itself
    /// does not count: it is the agent's, not Agent Harbor's
    /// (`specs/Agent-Anti-Halting.md` § "A command the agent backgrounded
    /// itself").
    #[must_use]
    pub fn is_at_capacity(&self) -> bool {
        self.processes.len().saturating_sub(self.agent_owned_len()) >= self.config.max_processes
    }

    /// How many registrations are agent-owned (none off Unix).
    fn agent_owned_len(&self) -> usize {
        #[cfg(unix)]
        {
            self.agent_owned.len()
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    /// Get the manager's configuration.
    #[must_use]
    pub fn config(&self) -> &ManagerConfig {
        &self.config
    }

    /// Find a process by its OS PID.
    ///
    /// Note that multiple background processes could theoretically have
    /// the same PID (if a process was terminated and its PID reused),
    /// so this returns only the first match.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID to search for
    ///
    /// # Returns
    ///
    /// A reference to the first matching process, or `None` if not found.
    #[must_use]
    pub fn find_by_pid(&self, pid: u32) -> Option<&BackgroundProcess> {
        self.processes.values().find(|p| p.pid == pid)
    }

    /// Update a process's status.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to update
    /// * `status` - The new status
    ///
    /// # Returns
    ///
    /// `true` if the process was found and updated, `false` otherwise.
    pub fn update_status(&mut self, id: Uuid, status: ProcessStatus) -> bool {
        if let Some(process) = self.processes.get_mut(&id) {
            process.set_status(status);
            true
        } else {
            false
        }
    }

    /// Update a process's PTY snapshot.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to update
    /// * `snapshot` - The new snapshot
    ///
    /// # Returns
    ///
    /// `true` if the process was found and updated, `false` otherwise.
    pub fn update_snapshot(&mut self, id: Uuid, snapshot: PtySnapshot) -> bool {
        if let Some(process) = self.processes.get_mut(&id) {
            process.set_snapshot(snapshot);
            true
        } else {
            false
        }
    }

    /// Refresh a process's timeout (extend its lifetime).
    ///
    /// This should be called when a process shows activity to prevent
    /// it from being expired prematurely.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to refresh
    ///
    /// # Returns
    ///
    /// `true` if the process was found and refreshed, `false` otherwise.
    pub fn refresh_timeout(&mut self, id: Uuid) -> bool {
        if let Some(process) = self.processes.get_mut(&id) {
            process.refresh_timeout();
            true
        } else {
            false
        }
    }

    /// The number of processes this manager has taken over (`auto_background`).
    #[cfg(unix)]
    #[must_use]
    pub fn taken_over_count(&self) -> usize {
        self.taken_over.len()
    }

    /// Take over a hung foreground command's process tree, rooted at
    /// `root_pid`.
    ///
    /// The command has already been detached from the agent and returned a
    /// synthetic exit code to it; this makes the manager the sole owner of the
    /// tree. A containment handle is attached over the whole tree (never a
    /// bare pid), and `terminal` — the PTY the recorder allocated for the
    /// command — enables `pty-snapshot` / `send-keys`. A tree may be taken
    /// over without a terminal (containment-only).
    ///
    /// # Errors
    ///
    /// - [`TakeoverError::Disabled`] when interactive background management is
    ///   off;
    /// - [`TakeoverError::AtCapacity`] at `max_concurrent`;
    /// - [`TakeoverError::Containment`] when the tree cannot be contained.
    #[cfg(unix)]
    pub fn take_over(
        &mut self,
        root_pid: u32,
        name: String,
        terminal: Option<TerminalSession>,
    ) -> Result<Uuid, TakeoverError> {
        self.take_over_as(root_pid, name, "", terminal)
    }

    /// [`Self::take_over`] with the id the **agent** was given for the
    /// command (the one the `[AH-ANTI-HALT]` block printed), which is what
    /// `ah agent pty-snapshot|send-keys|kill` will name. An empty
    /// `command_id` falls back to the registry's own UUID.
    ///
    /// # Errors
    ///
    /// See [`Self::take_over`].
    #[cfg(unix)]
    pub fn take_over_as(
        &mut self,
        root_pid: u32,
        name: String,
        command_id: &str,
        terminal: Option<TerminalSession>,
    ) -> Result<Uuid, TakeoverError> {
        self.ensure_can_take_over()?;
        let containment = TreeContainment::contain(root_pid)?;
        let id = self.register_as(root_pid, name, command_id);
        self.taken_over.insert(id, TakenOver::new(containment, terminal));
        self.record_in_lease(id);
        tracing::info!(
            component = "ah-background-proc",
            operation = "take_over",
            pid = root_pid,
            background_id = %id,
            "took a hung foreground command over; Agent Harbor now owns its tree"
        );
        Ok(id)
    }

    /// Reserve ownership of the tree rooted at `root_pid` **before** anything
    /// detaches it from the agent: the configuration is checked and the
    /// `ah-proc-contain` handle is attached here, so the only step left is
    /// [`Self::adopt_prepared`], which cannot fail.
    ///
    /// This is what makes "never half-detached" hold. Attaching the
    /// containment after the agent's call has already been released would
    /// leave a running, detached command in no manager — not terminated at
    /// session end, not reachable by `kill` — whenever the attach failed.
    ///
    /// The caller is the live monitor's single task, so no second takeover can
    /// take the capacity between this call and the adoption.
    ///
    /// # Errors
    ///
    /// - [`TakeoverError::Disabled`] when interactive background management is
    ///   off;
    /// - [`TakeoverError::AtCapacity`] at `max_concurrent`;
    /// - [`TakeoverError::Containment`] when the tree cannot be contained.
    #[cfg(unix)]
    pub fn prepare_take_over(
        &self,
        root_pid: u32,
        terminal: Option<TerminalSession>,
    ) -> Result<PreparedTakeover, TakeoverError> {
        self.ensure_can_take_over()?;
        Ok(PreparedTakeover {
            root_pid,
            entry: TakenOver::new(TreeContainment::contain(root_pid)?, terminal),
        })
    }

    /// Adopt a tree [`Self::prepare_take_over`] already reserved. Infallible
    /// by construction: the containment is attached and the capacity checked.
    #[cfg(unix)]
    pub fn adopt_prepared(&mut self, prepared: PreparedTakeover, name: String) -> Uuid {
        self.adopt_prepared_as(prepared, name, "")
    }

    /// [`Self::adopt_prepared`] with the id the agent was given for the
    /// command (see [`Self::take_over_as`]).
    #[cfg(unix)]
    pub fn adopt_prepared_as(
        &mut self,
        prepared: PreparedTakeover,
        name: String,
        command_id: &str,
    ) -> Uuid {
        let PreparedTakeover { root_pid, entry } = prepared;
        let id = self.register_as(root_pid, name, command_id);
        self.taken_over.insert(id, entry);
        self.record_in_lease(id);
        tracing::info!(
            component = "ah-background-proc",
            operation = "take_over",
            pid = root_pid,
            background_id = %id,
            "took a hung foreground command over; Agent Harbor now owns its tree"
        );
        id
    }

    /// Whether [`Self::take_over`] would accept another tree right now, as far
    /// as the configuration goes (enabled, below `max_concurrent`).
    ///
    /// A caller that must **detach** a command from the agent before it can
    /// hand the tree over (the live monitor's `auto_background` delivery) asks
    /// this first: once the agent has been told the command ended, a refusal
    /// would leave a tree nobody owns. Only the containment attach itself can
    /// still fail afterwards, and that happens when the tree is already gone.
    ///
    /// # Errors
    ///
    /// [`TakeoverError::Disabled`] or [`TakeoverError::AtCapacity`].
    #[cfg(unix)]
    pub fn ensure_can_take_over(&self) -> Result<(), TakeoverError> {
        if !self.config.enabled {
            return Err(TakeoverError::Disabled);
        }
        if self.taken_over.len() >= self.config.max_processes {
            return Err(TakeoverError::AtCapacity {
                max: self.config.max_processes,
            });
        }
        Ok(())
    }

    /// Terminate and reap **every** taken-over process tree.
    ///
    /// Called at session end (and from [`Drop`]) so a normal session end
    /// leaves no taken-over process running
    /// (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 2).
    /// Returns any pids still alive after the termination sequence across all
    /// trees (empty on success). Registry entries for the taken-over processes
    /// are removed too.
    pub fn terminate_all(&mut self) -> Vec<u32> {
        #[cfg(unix)]
        {
            let mut survivors = Vec::new();
            let taken: Vec<(Uuid, TakenOver)> = self.taken_over.drain().collect();
            for (id, mut entry) in taken {
                self.close_if_with_person(id, &mut entry);
                let root = entry.containment.root_pid();
                let left = entry.terminate();
                if !left.is_empty() {
                    tracing::warn!(
                        component = "ah-background-proc",
                        operation = "terminate_all",
                        pid = root,
                        ?left,
                        "a taken-over tree had survivors at session end"
                    );
                }
                survivors.extend(left);
                self.processes.remove(&id);
            }
            // Session end reaps the commands the agent backgrounded itself
            // too: nothing of the session outlives it.
            let agent_owned: Vec<(Uuid, AgentOwned)> = self.agent_owned.drain().collect();
            for (id, entry) in agent_owned {
                let root = entry.containment.root_pid();
                let left = entry.terminate();
                if !left.is_empty() {
                    tracing::warn!(
                        component = "ah-background-proc",
                        operation = "terminate_all",
                        pid = root,
                        ?left,
                        "a tree the agent backgrounded had survivors at session end"
                    );
                }
                survivors.extend(left);
                self.processes.remove(&id);
            }
            self.release_lease_if_clean(&survivors);
            survivors
        }
        #[cfg(not(unix))]
        {
            Vec::new()
        }
    }

    /// Send keystrokes to a taken-over process's terminal, resetting its
    /// auto-termination timer.
    ///
    /// Keys sent while the command is the agent's are the agent acting on
    /// it: they open a new deadline window, so the command is not handed to
    /// a person (the fallback routing) at the deadline it had before, only at
    /// the end of a window with no agent action in it. Keys sent while it is
    /// with a person are the person's (its deadline is suspended then).
    ///
    /// # Errors
    ///
    /// [`InteractError::NotFound`] / [`InteractError::NoTerminal`] /
    /// [`InteractError::Io`].
    #[cfg(unix)]
    pub fn send_keys(&mut self, id: Uuid, keys: &KeySequence) -> Result<(), InteractError> {
        if self.agent_owned.contains_key(&id) {
            // No terminal of Agent Harbor's: keys have nowhere to go.
            self.end_agent_owned_if_ended(id)?;
            return Err(InteractError::NoTerminal(id));
        }
        let entry = self.taken_over.get_mut(&id).ok_or(InteractError::NotFound(id))?;
        let terminal = entry.terminal.as_ref().ok_or(InteractError::NoTerminal(id))?;
        // A terminal's line discipline interprets the keys; a pipe-backed
        // process gets what a terminal would have done with them.
        terminal.send_keys(keys)?;
        if let Some(process) = self.processes.get_mut(&id) {
            // Interaction resets the auto-termination timer: a new deadline
            // window, with no agent action in it yet.
            process.refresh_timeout();
        }
        Ok(())
    }

    /// A snapshot of a taken-over process's current terminal screen.
    ///
    /// # Errors
    ///
    /// [`InteractError::NotFound`] / [`InteractError::NoTerminal`].
    #[cfg(unix)]
    pub fn pty_snapshot(&self, id: Uuid) -> Result<PtySnapshot, InteractError> {
        if let Some(entry) = self.agent_owned.get(&id) {
            let (lines, total_bytes) =
                Self::agent_owned_view(id, entry, crate::snapshot::DEFAULT_MAX_LINES)?;
            return Ok(PtySnapshot::new(lines, total_bytes));
        }
        let terminal = self
            .taken_over
            .get(&id)
            .ok_or(InteractError::NotFound(id))?
            .terminal
            .as_ref()
            .ok_or(InteractError::NoTerminal(id))?;
        Ok(terminal.snapshot(crate::snapshot::DEFAULT_MAX_LINES))
    }

    /// Terminate one taken-over process tree immediately (`ah agent kill`).
    ///
    /// Returns the pids still alive after the termination sequence (empty on
    /// success).
    ///
    /// # Errors
    ///
    /// [`InteractError::NotFound`] if no taken-over process has this id.
    #[cfg(unix)]
    pub fn kill_taken_over(&mut self, id: Uuid) -> Result<Vec<u32>, InteractError> {
        if self.agent_owned.contains_key(&id) {
            self.end_agent_owned_if_ended(id)?;
            let survivors =
                self.agent_owned.remove(&id).map(|entry| entry.terminate()).unwrap_or_default();
            self.processes.remove(&id);
            return Ok(survivors);
        }
        let mut entry = self.taken_over.remove(&id).ok_or(InteractError::NotFound(id))?;
        self.close_if_with_person(id, &mut entry);
        let survivors = entry.terminate();
        self.processes.remove(&id);
        Ok(survivors)
    }

    /// Whether `id` names a taken-over process.
    #[cfg(unix)]
    #[must_use]
    pub fn is_taken_over(&self, id: Uuid) -> bool {
        self.taken_over.contains_key(&id)
    }

    /// Install the owner's hook on hand-over transitions: a command handed to
    /// a person, handed back, or ending while with a person
    /// ([`HandoverTransition`]). Replaces any hook installed before.
    ///
    /// The hook runs synchronously inside the manager's methods — including
    /// [`Self::cleanup_expired`], [`Self::terminate_all`] and the manager's
    /// `Drop` — so it should hand the transition on rather than block.
    #[cfg(unix)]
    pub fn set_handover_observer(&mut self, observer: HandoverObserver) {
        self.handover_observer = ObserverSlot(Some(observer));
    }

    /// The owner reports how each taken-over command's root ends
    /// ([`Self::record_exit`]): the live recorder does, from the wait status
    /// the command's keeper reaps (`ah-command-relay`).
    ///
    /// The watchdog then keeps a command **with a person** whose tree it
    /// found gone open until that exit arrives, for at most
    /// [`EXIT_REPORT_GRACE`](crate::EXIT_REPORT_GRACE) from the tick that
    /// first found it gone, so its [`HandoverTransition::Ended`] carries the
    /// real status (`specs/Agent-Anti-Halting.md` § "Handing a command to a
    /// person").
    #[cfg(unix)]
    #[must_use]
    pub fn with_exit_reports(mut self) -> Self {
        self.exit_reports = true;
        self
    }

    /// Record how the taken-over command whose root is `root_pid` ended.
    /// Returns `false` when no taken-over tree has that root.
    ///
    /// It does not change the command's lifecycle while it is the agent's:
    /// an exited command stays listed until its deadline, as before, and is
    /// refused a hand-over as ended. A command **with a person** closes its
    /// item on the next watchdog pass, with this exit.
    #[cfg(unix)]
    pub fn record_exit(&mut self, root_pid: u32, exit: crate::handover::CommandExit) -> bool {
        let Some((key, entry)) = self
            .taken_over
            .iter_mut()
            .find(|(_, entry)| entry.containment.root_pid() == root_pid)
        else {
            return false;
        };
        entry.exit = Some(exit);
        tracing::debug!(
            component = "ah-background-proc",
            operation = "record_exit",
            background_id = %key,
            pid = root_pid,
            ?exit,
            "a taken-over command's root ended"
        );
        true
    }

    /// [`Self::set_handover_observer`], builder style.
    #[cfg(unix)]
    #[must_use]
    pub fn with_handover_observer(mut self, observer: HandoverObserver) -> Self {
        self.set_handover_observer(observer);
        self
    }

    /// Record the hang classification a process was taken over under
    /// (`interactive`, …), which the inbox item shows if it is handed to a
    /// person. Returns `false` when no process has the id.
    pub fn set_classification(&mut self, id: Uuid, classification: &str) -> bool {
        match self.processes.get_mut(&id) {
            Some(process) => {
                let classification = classification.trim();
                process.classification =
                    (!classification.is_empty()).then(|| classification.to_string());
                true
            }
            None => false,
        }
    }

    /// Hand a taken-over command to a person (`ah agent ask-user`).
    ///
    /// The command becomes an `interactive_command` inbox item — returned,
    /// and reported to the observer as [`HandoverTransition::HandedOver`] —
    /// and its auto-termination deadline is **suspended** until it is handed
    /// back ([`Self::hand_back`]) or ends. It returns at once; nothing waits
    /// for the person. `session_id` is the session the manager belongs to,
    /// which, with the command id and [`HandoverItem::handed_over_at_ms`],
    /// names the hand-over (never an inbox item id, which the inbox
    /// assigns); `reason` is the agent's `--reason` ([`HandoverItem::reason`]
    /// for the default).
    ///
    /// Only a command on a **pseudo-terminal** can be handed over. A
    /// pipe-backed one ([`TerminalSession::from_pipes`]) is refused like one
    /// without a terminal: the prompts a person is needed for (`sudo`, `ssh`,
    /// `gpg`) are written to and read from `/dev/tty`, which a pipe-backed
    /// command does not have, and the inbox card attaches to a PTY stream.
    ///
    /// # Errors
    ///
    /// Each refusal is distinct ([`HandoverError::refusal`]):
    /// [`HandoverError::Unknown`] / [`HandoverError::Ambiguous`] for an id
    /// that names no process or more than one; [`HandoverError::Ended`] for
    /// a command whose tree has no running member left (or whose exit was
    /// recorded); [`HandoverError::NoTerminal`] for a command taken over
    /// without a terminal, or merely registered rather than taken over;
    /// [`HandoverError::AlreadyWithPerson`] for a command already with one.
    #[cfg(unix)]
    pub fn ask_user(
        &mut self,
        id: &str,
        session_id: &str,
        reason: Option<&str>,
    ) -> Result<HandoverItem, HandoverError> {
        let key = self.resolve_for_handover(id)?;
        self.hand_over(key, session_id, reason)
    }

    /// The hand-over of [`Self::ask_user`], of the command `key`: by the
    /// agent (`ask-user`), or by the watchdog when the agent did not
    /// ([`Self::route_to_a_person`], with [`FALLBACK_REASON`]).
    #[cfg(unix)]
    fn hand_over(
        &mut self,
        key: Uuid,
        session_id: &str,
        reason: Option<&str>,
    ) -> Result<HandoverItem, HandoverError> {
        let command_id = self.command_id_of(key);
        let Some(entry) = self.taken_over.get(&key) else {
            return Err(HandoverError::NoTerminal(command_id));
        };
        let exit_recorded = entry.exit.is_some()
            || self.processes.get(&key).is_some_and(|process| process.status.is_terminated());
        if exit_recorded || entry.has_ended() {
            return Err(HandoverError::Ended(command_id));
        }
        if !entry.terminal.as_ref().is_some_and(TerminalSession::is_terminal) {
            return Err(HandoverError::NoTerminal(command_id));
        }
        if let Some(open) = &entry.with_person {
            return Err(HandoverError::AlreadyWithPerson {
                id: command_id,
                session_id: open.session_id.clone(),
                handed_over_at_ms: open.handed_over_at_ms,
            });
        }
        let last_output = entry.last_output(LAST_OUTPUT_LINES);
        let handed_over_at_ms =
            crate::handover::next_handover_ms(self.last_handover_ms, crate::handover::now_ms());
        self.last_handover_ms = Some(handed_over_at_ms);
        let (command_line, classification) = self
            .processes
            .get(&key)
            .map(|process| (process.name.clone(), process.classification.clone()))
            .unwrap_or_default();
        let item = HandoverItem {
            session_id: session_id.to_string(),
            command_id,
            command_line,
            classification,
            reason: crate::handover::item_reason(reason, &last_output),
            last_output,
            handed_over_at_ms,
        };
        if let Some(entry) = self.taken_over.get_mut(&key) {
            entry.with_person = Some(item.clone());
        }
        // A person answering a prompt is not an agent that forgot the
        // command: the watchdog leaves it alone until it is handed back.
        if let Some(process) = self.processes.get_mut(&key) {
            process.suspend_deadline();
        }
        tracing::info!(
            component = "ah-background-proc",
            operation = "ask_user",
            background_id = %key,
            session_id = %item.session_id,
            command_id = %item.command_id,
            handed_over_at_ms = item.handed_over_at_ms,
            "a taken-over command was handed to a person; its auto-termination is suspended"
        );
        self.notify(HandoverTransition::HandedOver { item: item.clone() });
        Ok(item)
    }

    /// Hand a command back from the person to the agent ("Hand back to the
    /// agent" on the inbox card).
    ///
    /// Its item closes ([`HandoverTransition::HandedBack`]) and its
    /// auto-termination deadline runs again with the **full** timeout,
    /// counted from now. Returns the closed item and the time left until the
    /// restarted deadline.
    ///
    /// # Errors
    ///
    /// [`HandoverError::Unknown`] / [`HandoverError::Ambiguous`] as for
    /// [`Self::ask_user`]; [`HandoverError::NotWithPerson`] for a command that
    /// is not with a person.
    #[cfg(unix)]
    pub fn hand_back(&mut self, id: &str) -> Result<(HandoverItem, Duration), HandoverError> {
        let key = self.resolve_for_handover(id)?;
        let command_id = self.command_id_of(key);
        let (item, last_output) = self
            .taken_over
            .get_mut(&key)
            .and_then(|entry| {
                let item = entry.with_person.take()?;
                // What is on its screen now was the person's to answer: only
                // a prompt printed after this goes back to a person.
                entry.handed_back();
                Some((item, entry.last_output(LAST_OUTPUT_LINES)))
            })
            .ok_or(HandoverError::NotWithPerson(command_id))?;
        let remaining = match self.processes.get_mut(&key) {
            Some(process) => {
                // The full timeout again, from now: the time with the person
                // is not held against the agent.
                process.resume_deadline();
                process.time_remaining()
            }
            None => Duration::ZERO,
        };
        tracing::info!(
            component = "ah-background-proc",
            operation = "hand_back",
            background_id = %key,
            session_id = %item.session_id,
            command_id = %item.command_id,
            handed_over_at_ms = item.handed_over_at_ms,
            "a command with a person was handed back to the agent; its auto-termination timer \
             restarted"
        );
        self.notify(HandoverTransition::HandedBack {
            item: item.clone(),
            last_output,
            at_ms: crate::handover::now_ms(),
        });
        Ok((item, remaining))
    }

    /// Type a **person's** keys into a command that is with a person (the
    /// inbox card's terminal, `person_keys`). Returns the command id.
    ///
    /// The check and the write are one step, so keys never reach a command
    /// that was handed back, or one that is the agent's. The keys are the
    /// person's: the command's deadline stays suspended and no agent action
    /// is counted. They are written to the command's terminal and nowhere
    /// else; nothing here logs them.
    ///
    /// # Errors
    ///
    /// [`HandoverError::Unknown`] / [`HandoverError::Ambiguous`] as for
    /// [`Self::ask_user`]; [`HandoverError::NotWithPerson`] for a command that
    /// is the agent's; [`HandoverError::Ended`] for one that has ended (or
    /// whose terminal no longer takes input).
    #[cfg(unix)]
    pub fn person_keys(
        &self,
        id: &str,
        keys: &crate::keys::PersonKeys,
    ) -> Result<String, HandoverError> {
        let key = self.resolve_for_handover(id)?;
        let command_id = self.command_id_of(key);
        let entry = self
            .taken_over
            .get(&key)
            .filter(|entry| entry.with_person.is_some())
            .ok_or_else(|| HandoverError::NotWithPerson(command_id.clone()))?;
        let exit_recorded = entry.exit.is_some()
            || self.processes.get(&key).is_some_and(|process| process.status.is_terminated());
        if exit_recorded || entry.has_ended() {
            return Err(HandoverError::Ended(command_id));
        }
        // A command with a person is on a pseudo-terminal (a hand-over
        // refuses any other), whose line discipline does what a terminal
        // does with the bytes.
        let terminal = entry
            .terminal
            .as_ref()
            .ok_or_else(|| HandoverError::NoTerminal(command_id.clone()))?;
        terminal
            .send(keys.as_bytes())
            .map_err(|_| HandoverError::Ended(command_id.clone()))?;
        Ok(command_id)
    }

    /// Write raw terminal input bytes into any taken-over command's interactive
    /// terminal (used by the WebUI subprocess terminal WebSocket).
    ///
    /// Unlike [`Self::person_keys`], this works for any taken-over command with
    /// an active terminal — whether explicitly handed to a person or directly
    /// opened by the operator in the Task Details feed — while keeping key
    /// contents secret via [`crate::keys::PersonKeys`].
    #[cfg(unix)]
    pub fn terminal_input(
        &self,
        id: &str,
        keys: &crate::keys::PersonKeys,
    ) -> Result<String, HandoverError> {
        let key = self.resolve_for_handover(id)?;
        let command_id = self.command_id_of(key);
        let entry = self
            .taken_over
            .get(&key)
            .ok_or_else(|| HandoverError::NoTerminal(command_id.clone()))?;
        let exit_recorded = entry.exit.is_some()
            || self.processes.get(&key).is_some_and(|process| process.status.is_terminated());
        if exit_recorded || entry.has_ended() {
            return Err(HandoverError::Ended(command_id));
        }
        let terminal = entry
            .terminal
            .as_ref()
            .ok_or_else(|| HandoverError::NoTerminal(command_id.clone()))?;
        terminal
            .send(keys.as_bytes())
            .map_err(|_| HandoverError::Ended(command_id.clone()))?;
        Ok(command_id)
    }

    /// Resize a taken-over command's interactive terminal.
    #[cfg(unix)]
    pub fn resize_terminal(&self, id: &str, cols: u16, rows: u16) -> Result<String, HandoverError> {
        let key = self.resolve_for_handover(id)?;
        let command_id = self.command_id_of(key);
        let entry = self
            .taken_over
            .get(&key)
            .ok_or_else(|| HandoverError::NoTerminal(command_id.clone()))?;
        let exit_recorded = entry.exit.is_some()
            || self.processes.get(&key).is_some_and(|process| process.status.is_terminated());
        if exit_recorded || entry.has_ended() {
            return Err(HandoverError::Ended(command_id));
        }
        let terminal = entry
            .terminal
            .as_ref()
            .filter(|t| t.is_terminal())
            .ok_or_else(|| HandoverError::NoTerminal(command_id.clone()))?;
        terminal
            .resize(cols, rows)
            .map_err(|_| HandoverError::Ended(command_id.clone()))?;
        Ok(command_id)
    }

    /// Terminate a command that is with a person (the inbox card's kill,
    /// `person_kill`), as `kill` does: its item closes as `Ended` with
    /// `terminated`. Returns the command id and the pids still alive after
    /// the termination sequence (empty on success).
    ///
    /// # Errors
    ///
    /// As [`Self::person_keys`], except that a command that has ended but is
    /// still held is terminated (its item closes as it would at the next
    /// tick).
    #[cfg(unix)]
    pub fn person_kill(&mut self, id: &str) -> Result<(String, Vec<u32>), HandoverError> {
        let key = self.resolve_for_handover(id)?;
        let command_id = self.command_id_of(key);
        if self.with_person(key).is_none() {
            return Err(HandoverError::NotWithPerson(command_id));
        }
        let survivors = self
            .kill_taken_over(key)
            .map_err(|_| HandoverError::NotWithPerson(command_id.clone()))?;
        self.release_lease_if_clean(&survivors);
        Ok((command_id, survivors))
    }

    /// Follow the terminal of a taken-over command on a pseudo-terminal (the
    /// inbox card's PTY stream, `watch_terminal`): its screen now and its
    /// output from here on ([`TerminalSession::watch`]). Any such command,
    /// with a person or not: it only reads, as [`Self::pty_snapshot`] does.
    ///
    /// # Errors
    ///
    /// [`HandoverError::Unknown`] / [`HandoverError::Ambiguous`];
    /// [`HandoverError::NoTerminal`] for a command without a pseudo-terminal;
    /// [`HandoverError::Ended`] for one whose terminal has closed.
    #[cfg(unix)]
    pub fn watch_terminal(&self, id: &str) -> Result<crate::control::TerminalWatch, HandoverError> {
        let key = self.resolve_for_handover(id)?;
        let command_id = self.command_id_of(key);
        let terminal = self
            .taken_over
            .get(&key)
            .and_then(|entry| entry.terminal.as_ref())
            .filter(|terminal| terminal.is_terminal())
            .ok_or_else(|| HandoverError::NoTerminal(command_id.clone()))?;
        let screen = terminal.watch().ok_or_else(|| HandoverError::Ended(command_id.clone()))?;
        Ok(crate::control::TerminalWatch {
            id: command_id,
            screen,
        })
    }

    /// [`Self::watch_terminal`], with its refusal as the control endpoint's
    /// answer (the body of the endpoint's `watch_terminal`).
    ///
    /// # Errors
    ///
    /// [`crate::control::ControlAnswer::HandoverRefused`], with the code
    /// (boxed: an answer is large beside the watch).
    #[cfg(unix)]
    pub fn watch_control(
        &self,
        id: &str,
    ) -> Result<crate::control::TerminalWatch, Box<crate::control::ControlAnswer>> {
        self.watch_terminal(id).map_err(|error| {
            Box::new(crate::control::ControlAnswer::HandoverRefused {
                refusal: error.refusal(),
                message: error.to_string(),
            })
        })
    }

    /// The hand-over of `id`, while it is with a person.
    #[cfg(unix)]
    #[must_use]
    pub fn with_person(&self, id: Uuid) -> Option<&HandoverItem> {
        self.taken_over.get(&id).and_then(|entry| entry.with_person.as_ref())
    }

    /// [`Self::resolve`], with its errors as hand-over refusals.
    #[cfg(unix)]
    fn resolve_for_handover(&self, id: &str) -> Result<Uuid, HandoverError> {
        self.resolve(id).map_err(|error| match error {
            InteractError::AmbiguousId(id) => HandoverError::Ambiguous(id),
            _ => HandoverError::Unknown(id.trim().to_string()),
        })
    }

    /// Hand `transition` to the observer, if one is installed.
    #[cfg(unix)]
    fn notify(&mut self, transition: HandoverTransition) {
        if let Some(observer) = self.handover_observer.0.as_mut() {
            observer(transition);
        }
    }

    /// Close the item of `entry` — being removed from the manager — if it is
    /// with a person: [`HandoverTransition::Ended`]. Called **before** the
    /// tree is terminated, so the last output is still on its screen; whether
    /// Agent Harbor is about to terminate it is read from the tree itself.
    #[cfg(unix)]
    fn close_if_with_person(&mut self, key: Uuid, entry: &mut TakenOver) {
        let Some(item) = entry.with_person.take() else {
            return;
        };
        let last_output = entry.last_output(LAST_OUTPUT_LINES);
        let exit = entry.exit.or_else(|| {
            self.processes
                .get(&key)
                .and_then(|process| process.status.exit_code())
                .map(crate::handover::CommandExit::Code)
        });
        // A root whose exit was reported ended by itself, even if a member it
        // left behind is still running (and is terminated with the tree).
        let terminated = exit.is_none() && !entry.has_ended();
        self.notify(HandoverTransition::Ended {
            item,
            exit,
            terminated,
            last_output,
            at_ms: crate::handover::now_ms(),
        });
    }

    /// The watchdog's pass over the commands **with a person**: one whose
    /// tree has no running member left, or whose exit was recorded, ended
    /// while with the person. Its item closes ([`HandoverTransition::Ended`])
    /// and it leaves the manager, its tree reaped and its container removed.
    ///
    /// Only these: a command that is the agent's keeps today's lifecycle
    /// (it stays until its deadline, or until its recorded exit is cleaned
    /// up).
    #[cfg(unix)]
    fn close_ended_with_person(&mut self) {
        let now = std::time::Instant::now();
        let exit_reports = self.exit_reports;
        let processes = &self.processes;
        let ended: Vec<Uuid> = self
            .taken_over
            .iter_mut()
            .filter_map(|(key, entry)| {
                entry.with_person.as_ref()?;
                if entry.exit.is_some()
                    || processes.get(key).is_some_and(|process| process.status.is_terminated())
                {
                    return Some(*key);
                }
                if !entry.has_ended() {
                    return None;
                }
                // The tree is gone. Its keeper reports the root's exit a
                // moment later; wait for it, within the grace.
                let waited = now.duration_since(*entry.gone_since.get_or_insert(now));
                (!exit_reports || waited >= crate::handover::EXIT_REPORT_GRACE).then_some(*key)
            })
            .collect();
        if ended.is_empty() {
            return;
        }
        let mut survivors = Vec::new();
        for key in ended {
            if let Some(mut entry) = self.taken_over.remove(&key) {
                self.close_if_with_person(key, &mut entry);
                survivors.extend(entry.terminate());
            }
            self.processes.remove(&key);
            tracing::info!(
                component = "ah-background-proc",
                operation = "cleanup_expired",
                background_id = %key,
                "a command ended while it was with a person"
            );
        }
        self.release_lease_if_clean(&survivors);
    }

    /// The watchdog's fallback routing (AAH-AREQ5, ICH1 D3): hand to a person,
    /// with [`FALLBACK_REASON`], each command on a pseudo-terminal that is
    /// the agent's and
    ///
    /// - shows a **secret prompt** ([`crate::handover::is_secret_prompt`] of
    ///   the last non-empty screen line, printed since its latest hand-back)
    ///   that has waited out the agent's grace
    ///   ([`crate::handover::secret_prompt_grace`]) or reached its deadline;
    ///   or
    /// - reached its **deadline** with no agent action in its current
    ///   window, unless the same prompt it was handed back with is still on
    ///   its screen (its terminal wrote nothing since the latest hand-back,
    ///   [`TakenOver::wrote_since_hand_back`]; since 2026-12-08). The window
    ///   is the time
    ///   since the timer last started (the takeover, the agent's latest keys,
    ///   the latest hand-back). Every agent action restarts the timer (keys)
    ///   or suspends it (`ask-user`), so a deadline that arrives always ends a
    ///   window without one: nothing the agent did in an earlier window keeps
    ///   the command from a person (`specs/Agent-Anti-Halting.md` § "Handing
    ///   a command to a person", "Routing without the agent", since
    ///   2026-12-07).
    ///
    /// The hand-over is [`Self::ask_user`]'s; a command it refuses (one that
    /// has ended) is left to the deadline. A screen is rendered only when its
    /// command wrote since the last tick
    /// (`specs/Agent-Anti-Halting.md` § "Handing a command to a person").
    #[cfg(unix)]
    fn route_to_a_person(&mut self) {
        let now = std::time::Instant::now();
        let mut due = Vec::new();
        for (key, entry) in &mut self.taken_over {
            if entry.with_person.is_some()
                || !entry.terminal.as_ref().is_some_and(TerminalSession::is_terminal)
            {
                continue;
            }
            let Some(process) = self.processes.get(key) else {
                continue;
            };
            if process.status.is_terminated() {
                continue;
            }
            entry.watch_for_secret_prompt(now);
            let expired = process.is_expired();
            let secret_prompt_due = entry.secret_prompt_since.is_some_and(|since| {
                expired
                    || now.duration_since(since)
                        >= crate::handover::secret_prompt_grace(process.timeout)
            });
            // Expiry itself means no agent action in the window: any would
            // have restarted (keys) or suspended (`ask-user`) the timer.
            // After a hand-back, only a screen that changed since is routed
            // again: the same prompt was the person's, and they gave it back
            // (the bound on re-routing; it is terminated below).
            let unattended = expired && entry.wrote_since_hand_back();
            if secret_prompt_due || unattended {
                due.push((*key, secret_prompt_due));
            }
        }
        let session_id = self.session_id.clone();
        for (key, secret_prompt) in due {
            match self.hand_over(key, &session_id, Some(FALLBACK_REASON)) {
                Ok(item) => tracing::info!(
                    component = "ah-background-proc",
                    operation = "route_to_a_person",
                    background_id = %key,
                    session_id = %item.session_id,
                    command_id = %item.command_id,
                    handed_over_at_ms = item.handed_over_at_ms,
                    secret_prompt,
                    "the agent did not hand a command a person could answer over; it was \
                     handed to a person instead of being terminated"
                ),
                Err(error) => {
                    // It ended: nothing to answer, and nothing to look at
                    // again until it writes; the deadline removes it.
                    if let Some(entry) = self.taken_over.get_mut(&key) {
                        entry.secret_prompt_since = None;
                    }
                    tracing::debug!(
                        component = "ah-background-proc",
                        operation = "route_to_a_person",
                        background_id = %key,
                        "not handed to a person: {error}"
                    );
                }
            }
        }
    }

    /// Answer one [`ControlOp`](crate::control::ControlOp) against this
    /// manager — the body of the recorder control endpoint
    /// (`ah agent pty-snapshot|send-keys|kill|list-background|ask-user`, and
    /// the REST service's hand-back).
    ///
    /// It lives here, beside the registry it reads, so the endpoint's
    /// plumbing cannot drift from what the manager can actually do, and so
    /// the id resolution ([`Self::resolve`]) is the same for every command.
    /// Every failure is an answer, never an error: the caller is a command
    /// whose output the agent reads, and it must learn *why*.
    #[cfg(unix)]
    pub fn answer_control(
        &mut self,
        session_id: &str,
        op: crate::control::ControlOp,
    ) -> crate::control::ControlAnswer {
        use crate::control::{ControlAnswer, ControlOp};

        match op {
            ControlOp::ListBackground {} => ControlAnswer::Background {
                session_id: session_id.to_string(),
                processes: self.background_entries(),
            },
            ControlOp::PtySnapshot { id, max_lines } => match self.resolve(&id) {
                Ok(key) => match self
                    .end_agent_owned_if_ended(key)
                    .and_then(|()| self.pty_snapshot_lines(key, max_lines))
                {
                    Ok((lines, total_bytes)) => ControlAnswer::Snapshot {
                        id: self.command_id_of(key),
                        lines,
                        total_bytes,
                    },
                    Err(error) => ControlAnswer::Refused {
                        message: error.to_string(),
                    },
                },
                Err(error) => ControlAnswer::Refused {
                    message: error.to_string(),
                },
            },
            ControlOp::SendKeys { id, keys } => match self.resolve(&id) {
                Ok(key) => {
                    let bytes = keys.to_bytes().len();
                    match self.send_keys(key, &keys) {
                        Ok(()) => ControlAnswer::KeysSent {
                            id: self.command_id_of(key),
                            bytes,
                        },
                        Err(error) => ControlAnswer::Refused {
                            message: error.to_string(),
                        },
                    }
                }
                Err(error) => ControlAnswer::Refused {
                    message: error.to_string(),
                },
            },
            ControlOp::Kill { id } => match self.resolve(&id) {
                Ok(key) => {
                    let named = self.command_id_of(key);
                    match self.kill_taken_over(key) {
                        Ok(survivors) => {
                            // Killing the last tree ends the session's claim
                            // on any process, so the lease goes with it.
                            self.release_lease_if_clean(&survivors);
                            ControlAnswer::Killed {
                                id: named,
                                survivors,
                            }
                        }
                        Err(error) => ControlAnswer::Refused {
                            message: error.to_string(),
                        },
                    }
                }
                Err(error) => ControlAnswer::Refused {
                    message: error.to_string(),
                },
            },
            ControlOp::AskUser { id, reason } => {
                match self.ask_user(&id, session_id, reason.as_deref()) {
                    Ok(item) => ControlAnswer::HandedToPerson {
                        id: item.command_id.clone(),
                        item,
                    },
                    Err(error) => ControlAnswer::HandoverRefused {
                        refusal: error.refusal(),
                        message: error.to_string(),
                    },
                }
            }
            ControlOp::HandBack { id } => match self.hand_back(&id) {
                Ok((item, remaining)) => ControlAnswer::HandedBack {
                    id: item.command_id,
                    session_id: item.session_id,
                    handed_over_at_ms: item.handed_over_at_ms,
                    auto_terminate_in_secs: remaining.as_secs(),
                },
                Err(error) => ControlAnswer::HandoverRefused {
                    refusal: error.refusal(),
                    message: error.to_string(),
                },
            },
            ControlOp::PersonKeys { id, keys } => match self.person_keys(&id, &keys) {
                Ok(id) => ControlAnswer::KeysSent {
                    id,
                    bytes: keys.len(),
                },
                Err(error) => ControlAnswer::HandoverRefused {
                    refusal: error.refusal(),
                    message: error.to_string(),
                },
            },
            ControlOp::PersonKill { id } => match self.person_kill(&id) {
                Ok((id, survivors)) => ControlAnswer::Killed { id, survivors },
                Err(error) => ControlAnswer::HandoverRefused {
                    refusal: error.refusal(),
                    message: error.to_string(),
                },
            },
            // A watch is a stream, served on its own connection through
            // `watch_control`; it has no one-line answer.
            ControlOp::WatchTerminal { id } => ControlAnswer::Refused {
                message: format!(
                    "the terminal of {id} is watched on a connection of its own, not answered"
                ),
            },
            ControlOp::TerminalInput { id, keys } => match self.terminal_input(&id, &keys) {
                Ok(id) => ControlAnswer::KeysSent {
                    id,
                    bytes: keys.len(),
                },
                Err(error) => ControlAnswer::HandoverRefused {
                    refusal: error.refusal(),
                    message: error.to_string(),
                },
            },
            ControlOp::ResizeTerminal { id, cols, rows } => {
                match self.resize_terminal(&id, cols, rows) {
                    Ok(id) => ControlAnswer::Resized {
                        id,
                        cols: cols.clamp(1, 500),
                        rows: rows.clamp(1, 500),
                    },
                    Err(error) => ControlAnswer::HandoverRefused {
                        refusal: error.refusal(),
                        message: error.to_string(),
                    },
                }
            }
        }
    }

    /// Every registered background process, as the control endpoint
    /// describes it, oldest first.
    #[cfg(unix)]
    #[must_use]
    pub fn background_entries(&self) -> Vec<crate::control::BackgroundEntry> {
        let mut entries: Vec<(std::time::Instant, crate::control::BackgroundEntry)> = self
            .processes
            .iter()
            .map(|(key, process)| {
                let taken = self.taken_over.get(key);
                let agent_owned = self.agent_owned.contains_key(key);
                (
                    process.created_at,
                    crate::control::BackgroundEntry {
                        id: process.command_id.clone(),
                        command: process.name.clone(),
                        pid: process.pid,
                        taken_over: taken.is_some(),
                        has_terminal: taken.is_some_and(|entry| entry.terminal.is_some()),
                        age_secs: process.age().as_secs(),
                        // The agent's own command has no deadline.
                        auto_terminate_in_secs: (!agent_owned)
                            .then(|| process.time_remaining().as_secs()),
                        origin: if agent_owned {
                            crate::control::BackgroundOrigin::Agent
                        } else {
                            crate::control::BackgroundOrigin::AgentHarbor
                        },
                        with_person_since_ms: taken
                            .and_then(|entry| entry.with_person.as_ref())
                            .map(|item| item.handed_over_at_ms),
                        status: match &process.status {
                            ProcessStatus::Running => "running".to_string(),
                            ProcessStatus::WaitingForInput => "waiting-for-input".to_string(),
                            ProcessStatus::Terminated {
                                exit_code: Some(code),
                            } => {
                                format!("terminated({code})")
                            }
                            ProcessStatus::Terminated { exit_code: None } => {
                                "terminated(signal)".to_string()
                            }
                        },
                    },
                )
            })
            .collect();
        entries
            .sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.id.cmp(&right.1.id)));
        entries.into_iter().map(|(_, entry)| entry).collect()
    }

    /// Whether `key` is a command the agent backgrounded itself (`false` off
    /// Unix, where there are none).
    fn is_agent_owned_key(&self, key: &Uuid) -> bool {
        #[cfg(unix)]
        {
            self.agent_owned.contains_key(key)
        }
        #[cfg(not(unix))]
        {
            let _ = key;
            false
        }
    }

    /// End the agent-owned entry `key` if no member of its tree runs any more,
    /// refusing the action that asked with [`InteractError::Ended`]. Every
    /// action on such a command checks this first, so one whose pid now names
    /// another process is never acted on.
    #[cfg(unix)]
    fn end_agent_owned_if_ended(&mut self, key: Uuid) -> Result<(), InteractError> {
        if self.agent_owned.get(&key).is_some_and(AgentOwned::has_ended) {
            self.agent_owned.remove(&key);
            self.processes.remove(&key);
            return Err(InteractError::Ended(key));
        }
        Ok(())
    }

    /// The watchdog's pass over the commands the agent backgrounded itself:
    /// every one whose tree no longer runs leaves the manager.
    #[cfg(unix)]
    fn end_agent_owned_that_ended(&mut self) {
        let ended: Vec<Uuid> = self
            .agent_owned
            .iter()
            .filter(|(_, entry)| entry.has_ended())
            .map(|(key, _)| *key)
            .collect();
        for key in ended {
            self.agent_owned.remove(&key);
            if let Some(process) = self.processes.remove(&key) {
                tracing::debug!(
                    component = "ah-background-proc",
                    operation = "cleanup_expired",
                    pid = process.pid,
                    command_id = %process.command_id,
                    "a command the agent backgrounded has ended"
                );
            }
        }
    }

    /// What `pty-snapshot` shows of an agent-owned command: the tail of its
    /// output file, or a refusal when it has none.
    #[cfg(unix)]
    fn agent_owned_view(
        key: Uuid,
        entry: &AgentOwned,
        max_lines: usize,
    ) -> Result<(Vec<String>, u64), InteractError> {
        if entry.has_ended() {
            return Err(InteractError::Ended(key));
        }
        entry
            .output
            .as_ref()
            .and_then(|output| output.tail(max_lines))
            .ok_or(InteractError::NoView(key))
    }

    /// The id the agent knows `key` by.
    #[cfg(unix)]
    fn command_id_of(&self, key: Uuid) -> String {
        self.processes
            .get(&key)
            .map_or_else(|| key.to_string(), |process| process.command_id.clone())
    }

    /// The screen and byte count of a taken-over process, bounded to
    /// `max_lines`.
    #[cfg(unix)]
    fn pty_snapshot_lines(
        &self,
        key: Uuid,
        max_lines: usize,
    ) -> Result<(Vec<String>, u64), InteractError> {
        if let Some(entry) = self.agent_owned.get(&key) {
            return Self::agent_owned_view(key, entry, max_lines.clamp(1, 1000));
        }
        let terminal = self
            .taken_over
            .get(&key)
            .ok_or(InteractError::NotFound(key))?
            .terminal
            .as_ref()
            .ok_or(InteractError::NoTerminal(key))?;
        let snapshot = terminal.snapshot(max_lines.clamp(1, 1000));
        Ok((snapshot.recent_output.clone(), snapshot.total_bytes))
    }

    /// Record a newly adopted tree in the session's lease: its root, every
    /// member the containment can see right now, and the kernel-side
    /// container directory the containment tier created for it, if any.
    ///
    /// The directory is the crash-recovery sweep's first and strongest
    /// recovery — `cgroup.kill` ends everything inside a cgroup whatever it
    /// forked into — so it is recorded at the moment the tree is taken over,
    /// before anything can be detached. Only a cgroup tier reports one, and
    /// the Linux cgroup v2 tier is Agent Notification Channel M13
    /// ([`TreeContainment::cgroup_dir`]), so on this build it records nothing
    /// and the sweep's cgroup pass is a no-op.
    #[cfg(unix)]
    fn record_in_lease(&mut self, id: Uuid) {
        let Some(entry) = self.taken_over.get(&id) else {
            return;
        };
        let members = Self::identities_of(entry);
        let cgroup = entry.containment.cgroup_dir();
        if let Some(lease) = self.lease.as_mut() {
            lease.track(members);
            if let Some(cgroup) = cgroup {
                lease.track_cgroup(cgroup);
            }
        }
    }

    /// Record every member the walker can see of every taken-over tree.
    ///
    /// Called from the watchdog tick ([`Self::cleanup_expired`]), so a
    /// descendant that appeared after the takeover — and one that has since
    /// reparented away from the tree, which the walker proved a member while
    /// it was still attached — is a seed of the next crash-recovery sweep.
    /// Members are only ever added: a process that has exited is a seed that
    /// matches nothing, which costs the sweep one identity check.
    #[cfg(unix)]
    pub fn refresh_lease_members(&mut self) {
        if self.lease.is_none() || (self.taken_over.is_empty() && self.agent_owned.is_empty()) {
            return;
        }
        let members: Vec<crate::lease::ProcessIdentity> = self
            .taken_over
            .values()
            .map(|entry| &entry.containment)
            .chain(self.agent_owned.values().map(|entry| &entry.containment))
            .flat_map(Self::identities_in)
            .collect();
        if let Some(lease) = self.lease.as_mut() {
            lease.track(members);
        }
    }

    /// The identities (pid **and** start time) of one taken-over tree: its
    /// root and everything the containment handle currently sees below it.
    #[cfg(unix)]
    fn identities_of(entry: &TakenOver) -> Vec<crate::lease::ProcessIdentity> {
        Self::identities_in(&entry.containment)
    }

    /// The identities of the tree `containment` holds: its root and every
    /// member it currently sees.
    #[cfg(unix)]
    fn identities_in(containment: &TreeContainment) -> Vec<crate::lease::ProcessIdentity> {
        std::iter::once(containment.root_pid())
            .chain(containment.members())
            .filter_map(crate::lease::ProcessIdentity::of)
            .collect()
    }

    /// Release the session's lease, if every tree it covered is gone.
    ///
    /// A lease is removed **only** on proof: one left behind costs the next
    /// `ah` a sweep, one removed early loses the tree for ever.
    #[cfg(unix)]
    fn release_lease_if_clean(&mut self, survivors: &[u32]) {
        if !survivors.is_empty() || !self.taken_over.is_empty() || !self.agent_owned.is_empty() {
            return;
        }
        if let Some(lease) = self.lease.as_mut() {
            lease.release();
        }
    }
}

impl Drop for BackgroundProcessManager {
    fn drop(&mut self) {
        // A dropped manager must leave no taken-over process behind. This is a
        // best-effort backstop; an owner that needs to observe survivors calls
        // `terminate_all()` explicitly.
        let _ = self.terminate_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// Test registering a process
    #[test]
    fn test_register() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register(12345, "test process".to_string());

        assert_eq!(manager.len(), 1);
        assert!(!manager.is_empty());

        let process = manager.get(id);
        assert!(process.is_some());

        if let Some(p) = process {
            assert_eq!(p.pid, 12345);
            assert_eq!(p.name, "test process");
            assert!(matches!(p.status, ProcessStatus::Running));
        }
    }

    /// Test getting and listing processes
    #[test]
    fn test_get_and_list() {
        let mut manager = BackgroundProcessManager::default();

        let id1 = manager.register(1, "process 1".to_string());
        let id2 = manager.register(2, "process 2".to_string());
        let id3 = manager.register(3, "process 3".to_string());

        // Test get
        assert!(manager.get(id1).is_some());
        assert!(manager.get(id2).is_some());
        assert!(manager.get(id3).is_some());
        assert!(manager.get(Uuid::new_v4()).is_none());

        // Test list
        let list = manager.list();
        assert_eq!(list.len(), 3);
    }

    /// Test removing a process
    #[test]
    fn test_remove() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register(100, "to remove".to_string());
        assert_eq!(manager.len(), 1);

        let removed = manager.remove(id);
        assert!(removed.is_some());
        assert_eq!(manager.len(), 0);

        // Removing again should return None
        let removed_again = manager.remove(id);
        assert!(removed_again.is_none());
    }

    /// Test automatic timeout cleanup
    #[test]
    fn test_auto_timeout() {
        // Use a very short timeout
        let config = ManagerConfig::default().with_timeout(Duration::from_millis(10));
        let mut manager = BackgroundProcessManager::new(config);

        let _id1 = manager.register(1, "should expire".to_string());
        let _id2 = manager.register(2, "should expire too".to_string());

        // Wait for expiration
        thread::sleep(Duration::from_millis(50));

        // Cleanup should remove all expired processes
        let expired = manager.cleanup_expired();
        assert_eq!(expired.len(), 2);
        assert!(manager.is_empty());
    }

    /// Test cleanup of terminated processes
    #[test]
    fn test_cleanup_terminated() {
        let config = ManagerConfig::default().with_auto_remove_terminated(true);
        let mut manager = BackgroundProcessManager::new(config);

        let id = manager.register(1, "will terminate".to_string());
        manager.update_status(id, ProcessStatus::Terminated { exit_code: Some(0) });

        let cleaned = manager.cleanup_expired();
        assert_eq!(cleaned.len(), 1);
        assert!(manager.is_empty());
    }

    /// Test list_waiting_for_input
    #[test]
    fn test_list_waiting_for_input() {
        let mut manager = BackgroundProcessManager::default();

        let id1 = manager.register(1, "running".to_string());
        let id2 = manager.register(2, "waiting".to_string());
        let id3 = manager.register(3, "also waiting".to_string());

        manager.update_status(id2, ProcessStatus::WaitingForInput);
        manager.update_status(id3, ProcessStatus::WaitingForInput);

        let waiting = manager.list_waiting_for_input();
        assert_eq!(waiting.len(), 2);

        // id1 should not be in the waiting list
        let waiting_ids: Vec<Uuid> = waiting.iter().map(|p| p.id).collect();
        assert!(!waiting_ids.contains(&id1));
        assert!(waiting_ids.contains(&id2));
        assert!(waiting_ids.contains(&id3));
    }

    /// Test list_active
    #[test]
    fn test_list_active() {
        let mut manager = BackgroundProcessManager::default();

        let id1 = manager.register(1, "running".to_string());
        let id2 = manager.register(2, "terminated".to_string());

        manager.update_status(id2, ProcessStatus::Terminated { exit_code: Some(0) });

        let active = manager.list_active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id1);
    }

    /// Test find_by_pid
    #[test]
    fn test_find_by_pid() {
        let mut manager = BackgroundProcessManager::default();

        manager.register(100, "process 100".to_string());
        manager.register(200, "process 200".to_string());

        let found = manager.find_by_pid(100);
        assert!(found.is_some());
        if let Some(p) = found {
            assert_eq!(p.name, "process 100");
        }

        let not_found = manager.find_by_pid(999);
        assert!(not_found.is_none());
    }

    /// Test capacity checking
    #[test]
    fn test_capacity() {
        let config = ManagerConfig::default().with_max_processes(3);
        let mut manager = BackgroundProcessManager::new(config);

        assert!(!manager.is_at_capacity());

        manager.register(1, "p1".to_string());
        manager.register(2, "p2".to_string());
        assert!(!manager.is_at_capacity());

        manager.register(3, "p3".to_string());
        assert!(manager.is_at_capacity());
    }

    /// Test update_snapshot
    #[test]
    fn test_update_snapshot() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register(1, "test".to_string());

        let snapshot = PtySnapshot::new(vec!["output line".to_string()], 100);
        assert!(manager.update_snapshot(id, snapshot));

        let process = manager.get(id);
        assert!(process.is_some());
        if let Some(p) = process {
            assert!(p.last_snapshot.is_some());
        }

        // Update non-existent process should return false
        assert!(!manager.update_snapshot(Uuid::new_v4(), PtySnapshot::empty()));
    }

    /// Test refresh_timeout
    ///
    /// Uses generously large timeouts (timeout = 500ms, sleeps = 100ms)
    /// so the post-refresh `is_expired` check has ~400ms of slack. The
    /// original 50ms / 30ms / 30ms numbers gave only 20ms of margin,
    /// which `thread::sleep` routinely drifts past under the
    /// 32-parallel-job load that `just test-rust` puts on the box.
    /// Per the project's "extend the shortest hard-coded timeout"
    /// recipe for parallel-load flakes, the fix is to scale up — not
    /// to retry, mark `#[serial]`, or weaken the assertion.
    #[test]
    fn test_refresh_timeout() {
        let timeout = Duration::from_millis(500);
        let wait_before_refresh = Duration::from_millis(100);
        let wait_after_refresh = Duration::from_millis(100);

        let config = ManagerConfig::default().with_timeout(timeout);
        let mut manager = BackgroundProcessManager::new(config);

        let id = manager.register(1, "test".to_string());

        // Wait, then refresh before the original deadline.
        thread::sleep(wait_before_refresh);
        assert!(manager.refresh_timeout(id));

        // Wait again. Total time-since-register is now ~200ms, but
        // time-since-refresh is ~100ms, well below the 500ms timeout.
        thread::sleep(wait_after_refresh);

        let process = manager.get(id);
        assert!(process.is_some());
        if let Some(p) = process {
            assert!(
                !p.is_expired(),
                "process must not be expired {}ms after refresh when timeout is {}ms",
                wait_after_refresh.as_millis(),
                timeout.as_millis()
            );
        }
    }

    /// Test register_with_timeout
    #[test]
    fn test_register_with_timeout() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register_with_timeout(
            1,
            "custom timeout".to_string(),
            Duration::from_secs(3600),
        );

        let process = manager.get(id);
        assert!(process.is_some());
        if let Some(p) = process {
            assert_eq!(p.timeout, Duration::from_secs(3600));
        }
    }

    /// Test configuration serialization
    #[test]
    fn test_config_serialization() {
        let config = ManagerConfig::default()
            .with_timeout(Duration::from_secs(120))
            .with_max_processes(50)
            .with_auto_remove_terminated(false);

        let json = serde_json::to_string(&config);
        assert!(json.is_ok(), "Failed to serialize config");

        let json_str = match &json {
            Ok(s) => s.as_str(),
            Err(_) => "",
        };
        let restored: Result<ManagerConfig, _> = serde_json::from_str(json_str);
        assert!(restored.is_ok(), "Failed to deserialize config");

        if let Ok(r) = restored {
            assert_eq!(r.max_processes, 50);
            assert!(!r.auto_remove_terminated);
        }
    }
}

/// Real-process coverage for the `auto_background` takeover's containment and
/// session-end teardown (Agent Notification Channel M11 phase 2, deliverable
/// "attach an `ah-proc-contain` containment handle to each `BackgroundProcess`
/// … so `cleanup_expired()` and session teardown terminate the entire OS
/// process tree of every taken-over command").
///
/// Every process is a root of an [`ah_test_process_tree::ProcessTree`], so a
/// failed assertion (or any panic) still tears the real trees down.
#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod taken_over_tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use ah_process_output::ReliableOutput;
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use ah_test_process_tree::ProcessTree;

    /// A `perl` on `PATH` (macOS ships `/usr/bin/perl`; the dev shell's is on
    /// `PATH` first).
    fn perl() -> PathBuf {
        crate::test_tools::require_on_path("perl")
    }

    /// This session's own cgroup v2 directory **if** the host lets us create
    /// a child of it — the precondition the Linux containment tier needs,
    /// probed the same way the tier itself would find out: by creating a
    /// directory and removing it again.
    ///
    /// `None` is a statement about the host (no cgroup v2, no delegation, a
    /// read-only `/sys/fs/cgroup`), not about the code under test, and the
    /// assertions that take it say which of the two they are making.
    #[cfg(target_os = "linux")]
    fn delegated_cgroup() -> Option<PathBuf> {
        let own = ah_proc_contain::linux::own_cgroup_dir()?;
        let probe = own.join(format!("ah-delegation-probe-{}", std::process::id()));
        std::fs::create_dir(&probe).ok()?;
        let _ = std::fs::remove_dir(&probe);
        Some(own)
    }

    /// A three-level tree whose leaf is a `setsid()` session leader that
    /// ignores `SIGTERM`: `perl`(root) → `perl`(P2) → `perl`(G, setsid,
    /// `SIGTERM` ignored). The leaf escapes the process group (so `killpg`
    /// would miss it) and survives `SIGTERM` (so only the `SIGKILL` stage can
    /// end it) — exactly what the containment termination sequence must reach.
    const TREE_SCRIPT: &str = r#"
use POSIX qw(setsid);
$|=1;
my $p2 = fork();
die unless defined $p2;
if ($p2 == 0) {
    my $g = fork();
    die unless defined $g;
    if ($g == 0) {
        POSIX::setsid();
        $SIG{TERM} = 'IGNORE';
        sleep 100000;
        exit 0;
    }
    sleep 100000;
    exit 0;
}
sleep 100000;
exit 0;
"#;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-background-proc-test-logs");
            let _ = std::fs::create_dir_all(&dir);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
            let file = std::fs::File::create(&path).expect("create test log");
            Self { path, file }
        }
        fn line(&mut self, message: impl AsRef<str>) {
            let _ = writeln!(self.file, "{}", message.as_ref());
        }
    }

    impl std::fmt::Display for TestLog {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            write!(f, "log={} ({size} bytes)", self.path.display())
        }
    }

    /// `ps`-reported process-group id of `pid`, or `None` if gone.
    ///
    /// macOS `ps` has no `sid` keyword, but `setsid()` also makes the process a
    /// process-group leader (`pgid == pid`), so a leaf whose `pgid` is its own
    /// pid and differs from the root's is exactly the `setsid()` escapee that
    /// `killpg` would miss and the PPID walk must still reach.
    fn process_group(pid: u32) -> Option<u32> {
        ps_field(pid, "pgid=")
    }

    fn ps_field(pid: u32, field: &str) -> Option<u32> {
        #[cfg(target_os = "linux")]
        {
            let index = match field {
                "ppid=" => 1,
                "pgid=" => 2,
                other => panic!("ps_field: no /proc/<pid>/stat field for {other}"),
            };
            proc_stat_fields(pid)?.get(index)?.parse().ok()
        }
        #[cfg(not(target_os = "linux"))]
        {
            use ah_process_output::ReliableOutput;
            let output = Command::new(ps())
                .args(["-o", field, "-p", &pid.to_string()])
                .reliable_output()
                .ok()?;
            let text = String::from_utf8_lossy(&output.stdout);
            text.split_whitespace().next()?.parse().ok()
        }
    }

    /// `ps`'s state letters for `pid` (`S`, `T`, `Z`, …), empty when gone.
    ///
    /// On Linux the state is read from `/proc/<pid>/stat` (NixOS has no
    /// `/bin/ps`): one letter, the one `ps` puts first.
    fn ps_stat(pid: u32) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            Some(
                proc_stat_fields(pid)
                    .and_then(|fields| fields.into_iter().next())
                    .unwrap_or_default(),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            use ah_process_output::ReliableOutput;
            let output = Command::new(ps())
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .reliable_output()
                .ok()?;
            Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
        }
    }

    /// The fields of `/proc/<pid>/stat` after the parenthesized command name
    /// (which may itself contain spaces and parentheses): state, ppid, pgrp,
    /// …; `None` when the process is gone.
    #[cfg(target_os = "linux")]
    fn proc_stat_fields(pid: u32) -> Option<Vec<String>> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, rest) = stat.rsplit_once(')')?;
        Some(rest.split_whitespace().map(str::to_string).collect())
    }

    /// `/bin/ps` where the system has one (macOS, the BSDs), else the `ps` on
    /// `PATH`.
    #[cfg(not(target_os = "linux"))]
    fn ps() -> &'static str {
        if std::path::Path::new("/bin/ps").is_file() {
            "/bin/ps"
        } else {
            "ps"
        }
    }

    /// Whether `pid` has terminated: gone from the table, or a zombie not yet
    /// reaped by its parent.
    fn terminated(pid: u32) -> bool {
        match ps_stat(pid) {
            Some(state) => state.is_empty() || state.starts_with('Z'),
            None => true,
        }
    }

    fn poll_until(deadline: Instant, mut done: impl FnMut() -> bool) -> bool {
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        done()
    }

    /// Spawn [`TREE_SCRIPT`] under `tree` and return the root pid once its full
    /// three-process tree (including the `setsid` leaf) is up.
    fn spawn_tree(tree: &mut ProcessTree, log: &mut TestLog) -> u32 {
        let mut command = Command::new(perl());
        command.args(["-e", TREE_SCRIPT]);
        let child = tree.spawn(&mut command).expect("spawn the perl tree");
        let root = child.id();
        log.line(format!("spawned root pid {root}"));
        // Wait for the containment to discover all three members, and for the
        // leaf to have called `setsid()`: it is a member from its `fork()`,
        // before it escapes the root's process group.
        let containment = TreeContainment::attach(root).expect("attach the root tree");
        let root_pgid = process_group(root);
        // Prove the leaf really escaped the process group via setsid: one
        // member leads its own process group and is not in the root's group,
        // which is exactly the escapee `killpg` would miss.
        let escaped_among = |members: &[u32]| {
            members.iter().any(|&pid| {
                pid != root && process_group(pid) == Some(pid) && process_group(pid) != root_pgid
            })
        };
        let mut escaped = false;
        let members_up = poll_until(Instant::now() + Duration::from_secs(10), || {
            let members = containment.members();
            escaped = escaped_among(&members);
            members.len() >= 3 && escaped
        });
        let members = containment.members();
        log.line(format!("members: {members:?}"));
        assert!(
            members.len() >= 3,
            "the perl tree did not reach three processes: {members:?} {log}"
        );
        assert!(
            members_up && escaped,
            "no member is a setsid process-group leader escaped from the root's group \
             (root_pgid={root_pgid:?}, members={members:?}): {log}"
        );
        root
    }

    fn assert_tree_dead(root: u32, members: &[u32], log: &mut TestLog) {
        let dead = poll_until(Instant::now() + Duration::from_secs(5), || {
            members.iter().all(|&pid| terminated(pid))
        });
        for &pid in members {
            log.line(format!(
                "post-terminate pid {pid}: stat={:?} terminated={}",
                ps_stat(pid),
                terminated(pid)
            ));
        }
        assert!(
            dead,
            "the taken-over tree rooted at {root} was not terminated (members {members:?}): {log}"
        );
    }

    /// The Verification test named in the milestone: a tree taken over by
    /// `auto_background` is terminated via `ah-proc-contain` — including its
    /// `setsid()` grandchild — when `cleanup_expired()` fires, when
    /// `terminate_all()` is called at session end, and on `Drop`.
    #[test]
    fn test_session_end_terminates_all_taken_over_background_processes() {
        let mut log = TestLog::new("session_end_terminates_all_taken_over");
        let mut tree = ProcessTree::new("bgproc_terminate_all");

        // --- Phase 1: cleanup_expired() terminates an expired taken-over tree.
        {
            let root = spawn_tree(&mut tree, &mut log);
            let members = TreeContainment::attach(root).expect("attach").members();
            let mut manager = BackgroundProcessManager::new(
                ManagerConfig::default().with_timeout(Duration::from_millis(1)),
            );
            let id = manager
                .take_over(root, "perl -e <tree>".to_string(), None)
                .expect("take over the tree");
            assert!(manager.is_taken_over(id), "{log}");
            assert_eq!(manager.taken_over_count(), 1, "{log}");
            // The 1 ms timeout has elapsed; cleanup terminates the whole tree.
            std::thread::sleep(Duration::from_millis(5));
            let removed = manager.cleanup_expired();
            assert_eq!(removed.len(), 1, "the expired entry is removed: {log}");
            assert_eq!(manager.taken_over_count(), 0, "{log}");
            log.line("phase 1: cleanup_expired");
            assert_tree_dead(root, &members, &mut log);
        }

        // --- Phase 2: terminate_all() at session end.
        {
            let root = spawn_tree(&mut tree, &mut log);
            let members = TreeContainment::attach(root).expect("attach").members();
            let mut manager = BackgroundProcessManager::default();
            let id = manager
                .take_over(root, "perl -e <tree>".to_string(), None)
                .expect("take over the tree");
            assert!(manager.is_taken_over(id), "{log}");
            let survivors = manager.terminate_all();
            assert!(
                survivors.is_empty(),
                "terminate_all left survivors {survivors:?}: {log}"
            );
            assert_eq!(manager.taken_over_count(), 0, "{log}");
            log.line("phase 2: terminate_all");
            assert_tree_dead(root, &members, &mut log);
        }

        // --- Phase 3: Drop terminates every remaining taken-over tree.
        let (root, members) = {
            let root = spawn_tree(&mut tree, &mut log);
            let members = TreeContainment::attach(root).expect("attach").members();
            let mut manager = BackgroundProcessManager::default();
            manager
                .take_over(root, "perl -e <tree>".to_string(), None)
                .expect("take over the tree");
            // Manager dropped here.
            (root, members)
        };
        log.line("phase 3: Drop");
        assert_tree_dead(root, &members, &mut log);
    }

    /// The identity-pinned walk, **on its own**, terminates the whole tree
    /// including the `setsid()` grandchild its parent's death reparented to
    /// pid 1.
    ///
    /// This is the tier every host has, and the only one a host with no
    /// cgroup v2, no delegation or a read-only `/sys/fs/cgroup` gets. It
    /// needs its own test because the Linux takeover path no longer runs it
    /// alone: `TreeContainment::contain` adds a cgroup whose `cgroup.kill`
    /// is an atomic backstop, and on a host that delegates one — which is
    /// the host this milestone was verified on — that backstop **masks** a
    /// broken walk. Every other termination test here goes through
    /// `contain`, so without this one, deleting the walk's
    /// `guard.signal_members(SIGKILL)` escalation (the defect this milestone
    /// found: `walker.kill_tree` re-lists the process table and can no
    /// longer attribute a grandchild that reparented to pid 1 when its
    /// parent died to the `SIGTERM`) passes the whole suite.
    ///
    /// `attach` is the walk-only tier by construction, which the `None`
    /// cgroup directory asserts rather than assumes.
    #[test]
    fn the_walk_tier_alone_terminates_a_reparented_setsid_grandchild() {
        let mut log = TestLog::new("the_walk_tier_alone_terminates_a_reparented_setsid_grandchild");
        let mut tree = ProcessTree::new("bgproc_walk_only_terminate");
        let root = spawn_tree(&mut tree, &mut log);
        let containment = TreeContainment::attach(root).expect("attach");
        let members = containment.members();
        assert_eq!(
            containment.cgroup_dir(),
            None,
            "`attach` is the walk alone, so no kernel-side container can be covering for \
             it: {log}"
        );
        log.line(format!("walk-only tree {root}: {members:?}"));

        let survivors = containment.terminate(
            crate::containment::DEFAULT_GRACEFUL_TIMEOUT,
            crate::containment::DEFAULT_FORCE_TIMEOUT,
        );
        assert!(
            survivors.is_empty(),
            "the walk alone left survivors {survivors:?}: {log}"
        );
        assert_tree_dead(root, &members, &mut log);
    }

    /// A reservation that is **released** rather than adopted leaves the
    /// agent's command exactly as it found it — alive, and in the cgroup it
    /// was in — and leaves nothing behind on the host.
    ///
    /// This is the path the live monitor takes when the takeover transport
    /// fails to detach the command: nothing reached the agent, so the
    /// command is still the agent's and must not be killed. On Linux the
    /// reservation has by then already migrated the whole tree into a cgroup
    /// of Agent Harbor's making, and that cgroup is named by no lease — the
    /// takeover was never adopted — so nothing would ever come back for it.
    /// Simply dropping the handle therefore leaves the agent's own command
    /// inside an orphaned directory, which is what this pins.
    #[test]
    fn a_released_reservation_gives_the_command_back_and_leaves_no_cgroup() {
        let mut log = TestLog::new("a_released_reservation_gives_the_command_back");
        let mut tree = ProcessTree::new("bgproc_release_reservation");
        let root = spawn_tree(&mut tree, &mut log);
        let members = TreeContainment::attach(root).expect("attach").members();

        let manager = BackgroundProcessManager::default();
        let prepared = manager.prepare_take_over(root, None).expect("reserve the tree");
        assert_eq!(prepared.root_pid(), root, "{log}");

        // Where the host delegates a cgroup, the reservation really moved
        // the tree into one: assert that first, so the release below is
        // undoing something rather than nothing.
        #[cfg(target_os = "linux")]
        let reserved_cgroup = delegated_cgroup().map(|own| {
            let dir = prepared.cgroup_dir().unwrap_or_else(|| {
                panic!(
                    "this host delegates {}, so the reservation must have made a cgroup: \
                     {log}",
                    own.display()
                )
            });
            let inside = std::fs::read_to_string(dir.join("cgroup.procs"))
                .unwrap_or_else(|error| panic!("read {}: {error}: {log}", dir.display()));
            let inside: Vec<u32> = inside.lines().filter_map(|l| l.trim().parse().ok()).collect();
            log.line(format!("reserved {dir:?}: {inside:?}"));
            assert!(
                inside.contains(&root),
                "the reserved tree is inside its cgroup: {inside:?} {log}"
            );
            dir
        });

        prepared.release();

        // The command is the agent's again: alive, every member of it.
        for &pid in &members {
            assert!(
                !terminated(pid),
                "releasing a reservation must not kill the command (pid {pid}, stat={:?}): \
                 {log}",
                ps_stat(pid)
            );
        }
        // And nothing of the reservation is left on the host.
        #[cfg(target_os = "linux")]
        if let Some(dir) = reserved_cgroup {
            assert!(
                !dir.exists(),
                "a released reservation removes its cgroup ({}): {log}",
                dir.display()
            );
            let own = ah_proc_contain::linux::own_cgroup_dir().expect("our own cgroup");
            let text = std::fs::read_to_string(format!("/proc/{root}/cgroup"))
                .unwrap_or_else(|error| panic!("read the command's cgroup: {error}: {log}"));
            let relative = text
                .lines()
                .find_map(|line| line.strip_prefix("0::"))
                .unwrap_or_default()
                .trim();
            assert_eq!(
                std::path::Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/')),
                own,
                "the released command is back in the cgroup it came from: {log}"
            );
        }

        // Clean up: the command is the agent's, so this test owns ending it.
        let leftover = TreeContainment::attach(root).expect("attach");
        let survivors = leftover.terminate(Duration::from_millis(200), Duration::from_secs(2));
        assert!(survivors.is_empty(), "{survivors:?} {log}");
    }

    /// A disabled manager refuses to take a command over, and the real tree it
    /// was pointed at is untouched (the caller falls back to queue delivery).
    #[test]
    fn test_disabled_manager_refuses_takeover() {
        let mut log = TestLog::new("disabled_manager_refuses_takeover");
        let mut tree = ProcessTree::new("bgproc_disabled");
        let root = spawn_tree(&mut tree, &mut log);
        let mut manager =
            BackgroundProcessManager::new(ManagerConfig::default().with_enabled(false));
        let result = manager.take_over(root, "perl -e <tree>".to_string(), None);
        assert!(
            matches!(result, Err(TakeoverError::Disabled)),
            "a disabled manager must refuse: {result:?} {log}"
        );
        assert_eq!(manager.taken_over_count(), 0, "{log}");
        assert!(!terminated(root), "the tree must be left running: {log}");
        // ProcessTree tears the real tree down at end of scope.
    }

    /// A taken-over process that keeps running on a recorder-owned PTY can be
    /// snapshotted, fed input through the manager, and killed — the
    /// interactive half of the `auto_background` takeover (`PtyScreenBuffer` /
    /// `KeySequence`).
    #[test]
    fn test_takeover_terminal_snapshot_send_keys_and_kill() {
        use std::os::fd::{AsRawFd as _, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        let mut log = TestLog::new("takeover_terminal_snapshot_send_keys_and_kill");
        let mut tree = ProcessTree::new("bgproc_terminal");

        // A recorder-owned PTY the taken-over process runs on.
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let master: OwnedFd = pty.master;
        let slave: OwnedFd = pty.slave;
        // Keep the master out of the child so its EOF is observable once we
        // close ours.
        set_cloexec(master.as_raw_fd());

        // An echoing reader: each input line comes back as `GOT:<line>`.
        let slave_fd = slave.as_raw_fd();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "while IFS= read -r line; do echo \"GOT:$line\"; done"]);
        // SAFETY: pre_exec runs in the forked child before exec; it only makes
        // async-signal-safe syscalls (setsid, dup2) on the inherited slave fd.
        unsafe {
            command.pre_exec(move || {
                libc::setsid();
                for target in 0..=2 {
                    if libc::dup2(slave_fd, target) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = tree.spawn(&mut command).expect("spawn the PTY reader");
        let pid = child.id();
        drop(slave); // only the child needs the slave

        let terminal = TerminalSession::new(master, 80, 24, b"").expect("terminal session");
        let mut manager = BackgroundProcessManager::default();
        let id = manager
            .take_over(pid, "sh -c <echo reader>".to_string(), Some(terminal))
            .expect("take over the PTY-backed process");

        // Send input through the manager; the process echoes it back onto the
        // PTY, which the snapshot renders.
        manager
            .send_keys(id, &KeySequence::from_text("hello").enter())
            .expect("send keys");
        let saw = poll_until(Instant::now() + Duration::from_secs(5), || {
            manager
                .pty_snapshot(id)
                .map(|snap| snap.recent_output.iter().any(|line| line.contains("GOT:hello")))
                .unwrap_or(false)
        });
        let snapshot = manager.pty_snapshot(id).expect("snapshot");
        log.line(format!("snapshot: {:?}", snapshot.recent_output));
        assert!(
            saw,
            "the snapshot must show the echoed input: {:?}: {log}",
            snapshot.recent_output
        );
        assert!(snapshot.total_bytes > 0, "{log}");

        // Kill terminates the whole tree.
        let survivors = manager.kill_taken_over(id).expect("kill");
        assert!(
            survivors.is_empty(),
            "kill left survivors {survivors:?}: {log}"
        );
        assert!(!manager.is_taken_over(id), "{log}");
        let gone = poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid));
        assert!(gone, "the taken-over process must be killed: {log}");
    }

    /// Ctrl-C sent through the manager reaches a taken-over process the way a
    /// user's keystroke would: the PTY's line discipline turns `0x03` into
    /// `SIGINT` for the terminal's foreground process group, which ends a
    /// process blocked reading its terminal.
    ///
    /// The line discipline signals only a session whose controlling terminal
    /// the PTY is, and the tree's root cannot `setsid()` (an
    /// [`ProcessTree`] root already leads its own process group), so the root
    /// forks the reader into a new session that takes the PTY as its
    /// controlling terminal (`TIOCSCTTY`, passed in for the platform).
    #[test]
    fn test_takeover_terminal_ctrl_c_interrupts_the_process() {
        use std::os::fd::{AsRawFd as _, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        const SESSION_SCRIPT: &str = r#"
use POSIX ();
my $tiocsctty = shift @ARGV;
my $pid = fork();
die "fork: $!" unless defined $pid;
if ($pid == 0) {
    POSIX::setsid() or die "setsid: $!";
    ioctl(STDIN, $tiocsctty, 0) or die "TIOCSCTTY: $!";
    exec("/bin/sh", "-c", "echo READY; read line; echo NOT-INTERRUPTED") or die "exec: $!";
}
waitpid($pid, 0);
exit 0;
"#;

        let mut log = TestLog::new("takeover_terminal_ctrl_c_interrupts_the_process");
        let mut tree = ProcessTree::new("bgproc_ctrl_c");
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let master: OwnedFd = pty.master;
        let slave: OwnedFd = pty.slave;
        set_cloexec(master.as_raw_fd());

        let slave_fd = slave.as_raw_fd();
        let mut command = Command::new(perl());
        // Rendered from whatever integer type the platform gives `TIOCSCTTY`
        // (`c_ulong` here): no cast, which would be redundant where that is
        // already `u64` and lossy to pin anywhere else.
        command.args(["-e", SESSION_SCRIPT, &libc::TIOCSCTTY.to_string()]);
        // SAFETY: pre_exec runs in the forked child before exec; it only calls
        // the async-signal-safe dup2 on the inherited slave fd.
        unsafe {
            command.pre_exec(move || {
                for target in 0..=2 {
                    if libc::dup2(slave_fd, target) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = tree.spawn(&mut command).expect("spawn the session root");
        let root = child.id();
        drop(slave);

        let terminal = TerminalSession::new(master, 80, 24, b"").expect("terminal session");
        let mut manager = BackgroundProcessManager::default();
        let id = manager
            .take_over(root, "sh -c <read>".to_string(), Some(terminal))
            .expect("take over the PTY-backed tree");
        let ready = poll_until(Instant::now() + Duration::from_secs(5), || {
            manager
                .pty_snapshot(id)
                .map(|snap| snap.recent_output.iter().any(|line| line.contains("READY")))
                .unwrap_or(false)
        });
        let snapshot = manager.pty_snapshot(id).expect("snapshot");
        log.line(format!("before Ctrl-C: {:?}", snapshot.recent_output));
        assert!(ready, "the reader reached its read: {log}");
        let members = TreeContainment::attach(root).expect("attach").members();
        log.line(format!("members: {members:?}"));
        assert_eq!(members.len(), 2, "the root and its reader: {log}");
        assert!(
            !terminated(root),
            "blocked on its terminal, not ended: {log}"
        );

        manager
            .send_keys(id, &KeySequence::new().key(crate::keys::SpecialKey::CtrlC))
            .expect("send Ctrl-C");
        let interrupted = poll_until(Instant::now() + Duration::from_secs(5), || {
            members.iter().all(|&pid| terminated(pid))
        });
        let snapshot = manager.pty_snapshot(id).expect("snapshot");
        log.line(format!("after Ctrl-C: {:?}", snapshot.recent_output));
        assert!(
            interrupted,
            "Ctrl-C must end the blocked reader (and so its root): {log}"
        );
        assert!(
            !snapshot.recent_output.iter().any(|line| line.contains("NOT-INTERRUPTED")),
            "the read was interrupted, not satisfied: {log}"
        );
        let survivors = manager.terminate_all();
        assert!(survivors.is_empty(), "{survivors:?} {log}");
    }

    /// A command taken over from an agent that gave it pipes (or a file) runs
    /// on pipes the recorder holds: its outputs are shown as lines on the
    /// snapshot (a pipe's bare newlines rendered as a terminal would print
    /// them, not as a staircase), text and Enter reach its standard input as a
    /// line, Ctrl-C reaches its process group as `SIGINT` (no line discipline
    /// would turn the key into one), and Ctrl-D closes its input.
    #[test]
    fn test_pipe_backed_takeover_snapshot_send_keys_ctrl_c_and_ctrl_d() {
        use std::os::fd::OwnedFd;

        let mut log = TestLog::new("pipe_backed_takeover");
        let mut tree = ProcessTree::new("bgproc_pipes");
        let spawn_reader = |tree: &mut ProcessTree| {
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "echo READY; while IFS= read -r line; do echo \"GOT:$line\"; done; echo EOF-SEEN; \
                     sleep 100000",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            let child = tree.spawn(&mut command).expect("spawn the pipe reader");
            let pid = child.id();
            let stdin: OwnedFd = child.stdin.take().expect("stdin").into();
            let stdout: OwnedFd = child.stdout.take().expect("stdout").into();
            // The tree's root leads its own process group, as a taken-over
            // command leads its own session.
            let terminal =
                TerminalSession::from_pipes(Some(stdin), vec![stdout], pid, 80, 24, b"earlier: ")
                    .expect("pipe-backed session");
            (pid, terminal)
        };
        let lines = |manager: &BackgroundProcessManager, id| {
            manager.pty_snapshot(id).map(|snap| snap.recent_output).unwrap_or_default()
        };

        let (pid, terminal) = spawn_reader(&mut tree);
        assert!(!terminal.is_terminal() && terminal.master_fd().is_none());
        let mut manager = BackgroundProcessManager::default();
        let id = manager
            .take_over(pid, "sh -c <pipe reader>".to_string(), Some(terminal))
            .expect("take over the pipe-backed process");
        manager
            .send_keys(id, &KeySequence::from_text("hello").enter())
            .expect("send keys");
        let echoed = poll_until(Instant::now() + Duration::from_secs(5), || {
            lines(&manager, id).iter().any(|line| line == "GOT:hello")
        });
        log.line(format!("after hello: {:?}", lines(&manager, id)));
        assert!(
            echoed,
            "the line reached the process, and its answer is a line of its own (no staircase): \
             {:?}: {log}",
            lines(&manager, id)
        );
        assert_eq!(
            lines(&manager, id)[0],
            "earlier: READY",
            "the screen starts with what the process printed before the takeover: {log}"
        );
        manager
            .send_keys(id, &KeySequence::new().key(crate::keys::SpecialKey::CtrlC))
            .expect("send Ctrl-C");
        let interrupted = poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid));
        log.line(format!("after Ctrl-C: {:?}", lines(&manager, id)));
        assert!(
            interrupted,
            "Ctrl-C (SIGINT to the group) ended the reader: {log}"
        );
        assert!(
            !lines(&manager, id).iter().any(|line| line == "EOF-SEEN"),
            "it was interrupted, not given end-of-file: {log}"
        );
        assert!(manager.terminate_all().is_empty(), "{log}");

        // Ctrl-D: end of input.
        let (pid, terminal) = spawn_reader(&mut tree);
        let id = manager
            .take_over(pid, "sh -c <pipe reader>".to_string(), Some(terminal))
            .expect("take over the second reader");
        manager
            .send_keys(id, &KeySequence::new().key(crate::keys::SpecialKey::CtrlD))
            .expect("send Ctrl-D");
        let eof = poll_until(Instant::now() + Duration::from_secs(5), || {
            lines(&manager, id).iter().any(|line| line == "EOF-SEEN")
        });
        log.line(format!("after Ctrl-D: {:?}", lines(&manager, id)));
        assert!(eof, "Ctrl-D closed the process's input: {log}");
        assert!(
            manager.send_keys(id, &KeySequence::from_text("late")).is_err(),
            "nothing more can be typed once the input is closed: {log}"
        );
        assert!(manager.terminate_all().is_empty(), "{log}");
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid)),
            "{log}"
        );
    }

    /// The block's "LAST OUTPUT" lines are what a terminal would show of the
    /// bytes: a pipe's bare newlines start new lines, carriage-return progress
    /// redraws collapse, escape sequences are interpreted rather than quoted.
    #[test]
    fn test_rendered_lines_show_output_as_a_terminal_would() {
        let piped = b"step 1\nprogress 10%\rprogress 99%\n\x1b[1mbold\x1b[0m prompt> ";
        assert_eq!(
            crate::pty_screen::rendered_lines(piped, true, 80, 10),
            vec!["step 1", "progress 99%", "bold prompt> "]
        );
        assert_eq!(
            crate::pty_screen::rendered_lines(b"a\r\nb\r\nc", false, 80, 2),
            vec!["b", "c"]
        );
        assert!(crate::pty_screen::rendered_lines(b"", true, 80, 10).is_empty());
    }

    fn set_cloexec(fd: i32) {
        // SAFETY: fcntl on a live fd.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }

    /// `max_concurrent` is honoured.
    #[test]
    fn test_takeover_respects_max_concurrent() {
        let mut log = TestLog::new("takeover_respects_max_concurrent");
        let mut tree = ProcessTree::new("bgproc_capacity");
        let root_a = spawn_tree(&mut tree, &mut log);
        let root_b = spawn_tree(&mut tree, &mut log);
        let mut manager =
            BackgroundProcessManager::new(ManagerConfig::default().with_max_processes(1));
        assert!(manager.ensure_can_take_over().is_ok(), "{log}");
        manager.take_over(root_a, "a".to_string(), None).expect("first takeover fits");
        // The pre-flight a detaching caller asks before it detaches anything.
        assert!(
            matches!(
                manager.ensure_can_take_over(),
                Err(TakeoverError::AtCapacity { max: 1 })
            ),
            "{log}"
        );
        let second = manager.take_over(root_b, "b".to_string(), None);
        assert!(
            matches!(second, Err(TakeoverError::AtCapacity { max: 1 })),
            "the second takeover must be refused at capacity: {second:?} {log}"
        );
        assert!(!terminated(root_b), "a refused tree is left alone: {log}");
        let _ = manager.terminate_all();
    }

    /// Removing a taken-over process from the registry terminates its tree —
    /// it is never merely forgotten, which would leave a tree no one owns.
    #[test]
    fn test_removing_a_taken_over_process_terminates_its_tree() {
        let mut log = TestLog::new("removing_a_taken_over_process_terminates_its_tree");
        let mut tree = ProcessTree::new("bgproc_remove");
        let root = spawn_tree(&mut tree, &mut log);
        let members = TreeContainment::attach(root).expect("attach").members();
        let mut manager = BackgroundProcessManager::default();
        let id = manager
            .take_over(root, "perl -e <tree>".to_string(), None)
            .expect("take over the tree");
        let removed = manager.remove(id);
        assert!(removed.is_some(), "the registry entry is returned: {log}");
        assert!(!manager.is_taken_over(id), "{log}");
        assert_eq!(manager.taken_over_count(), 0, "{log}");
        assert_tree_dead(root, &members, &mut log);
    }

    /// A `perl` that calls `setsid()`, double-forks and leaves a child
    /// carrying the session tag with no tagged parent: the descendant the
    /// lease's identity seeds cannot name, and the only thing that still
    /// links it to its session is its **kernel** environment.
    const ORPHAN_SCRIPT: &str = r#"
use POSIX qw(setsid);
$|=1;
POSIX::setsid();
my $child = fork();
die unless defined $child;
if ($child == 0) {
    open(my $fh, '>', $ENV{'ORPHAN_PIDFILE'}) or die;
    print $fh "$$\n";
    close($fh);
    sleep 100000;
    exit 0;
}
# The parent exits at once, so the child is reparented to launchd/init, or
# to the nearest child subreaper above it (systemd --user, a container init).
exit 0;
"#;

    /// Spawn an orphan tagged `session_id` and return its pid once it has
    /// been reparented away from its exited parent.
    ///
    /// Where it goes depends on the host: to its nearest living ancestor that
    /// is a child subreaper (`systemd --user` when the tests run in a
    /// `systemd-run --user` unit, a container's init), and to pid 1 only when
    /// there is none (<https://man7.org/linux/man-pages/man2/prctl.2.html>,
    /// `PR_SET_CHILD_SUBREAPER`). So the wait is for the orphan to leave its
    /// parent, not for any one new parent.
    fn spawn_tagged_orphan(
        tree: &mut ProcessTree,
        dir: &std::path::Path,
        name: &str,
        session_id: &str,
        log: &mut TestLog,
    ) -> u32 {
        let pidfile = dir.join(format!("{name}.pid"));
        let mut command = Command::new(perl());
        command
            .args(["-e", ORPHAN_SCRIPT])
            .env(crate::lease::SESSION_ID_ENV, session_id)
            .env("ORPHAN_PIDFILE", &pidfile);
        let parent = tree.spawn(&mut command).expect("spawn the orphan's parent");
        let parent_pid = parent.id();
        let _ = parent.wait();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut pid = 0u32;
        let reparented = poll_until(deadline, || {
            pid = std::fs::read_to_string(&pidfile)
                .unwrap_or_default()
                .trim()
                .parse()
                .unwrap_or(0);
            pid != 0 && ps_field(pid, "ppid=").is_some_and(|ppid| ppid != parent_pid)
        });
        log.line(format!(
            "{name}: parent {parent_pid} exited; orphan pid {pid} ppid={:?}",
            ps_field(pid, "ppid=")
        ));
        assert!(
            reparented,
            "the {name} orphan must leave its exited parent {parent_pid} (pid={pid}): {log}"
        );
        pid
    }

    /// Crash recovery, end to end (Agent Notification Channel M11 phase 3;
    /// `specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 3).
    ///
    /// The scene is what a `SIGKILL`ed recorder leaves behind: a lease whose
    /// owner `(pid, start_time)` is no longer alive, a taken-over tree still
    /// running (including a `setsid()` grandchild that ignores `SIGTERM`),
    /// and a descendant that double-forked out of that tree and was
    /// reparented (to pid 1, or to a subreaper above the test), reachable
    /// only through the `AH_SESSION_ID` in its kernel environment.
    ///
    /// `reap_orphaned_leases` must end both — the tree through the lease's
    /// identity seeds, the orphan through the OS-level environment sweep —
    /// and must touch neither of the two processes that are **not** the
    /// crashed session's:
    ///
    /// * a live process whose pid is recorded as a tracked member but whose
    ///   start time differs (the kernel reused the pid): signalling it would
    ///   be the recycled-pid bug every identity check in this code exists to
    ///   prevent;
    /// * an orphan tagged with **another** session's id — another
    ///   workspace's, or another installation's, processes.
    ///
    /// Another *user's* processes cannot be created by a test that does not
    /// run as root, so they are not simulated here. They are excluded by
    /// construction rather than by a comparison this code makes: the kernel
    /// serves a process's environment only to a reader privileged for it
    /// (same uid on macOS, `ptrace` access on Linux), so another user's
    /// process answers the tag read with an error and is skipped — and every
    /// seed is a `(pid, start_time)` the crashed Agent Harbor itself
    /// recorded, which was its own child.
    #[test]
    fn test_crash_recovery_reaps_orphaned_taken_over_processes() {
        let mut log = TestLog::new("crash_recovery_reaps_orphaned_taken_over_processes");
        let mut tree = ProcessTree::new("bgproc_crash_recovery");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let session_id = format!("ses_crash_{}", std::process::id());
        let other_session = format!("ses_other_{}", std::process::id());

        // The taken-over tree the crashed recorder owned.
        let root = spawn_tree(&mut tree, &mut log);
        let tree_members = TreeContainment::attach(root).expect("attach").members();
        log.line(format!("taken-over tree {root}: {tree_members:?}"));

        // A second taken-over tree, reachable **only** through the cgroup
        // the containment tier put it in: none of its pids is a lease seed
        // and none of its processes carries the session tag, so if
        // `cgroup.kill` does not happen, nothing else in the sweep can end
        // it. This is the Linux kernel-side backstop
        // (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees"), and
        // it is asserted only where the host actually delegates a cgroup —
        // `contained_cgroup` is `None` otherwise, and the reason is logged
        // rather than the assertion quietly dropped.
        #[cfg(target_os = "linux")]
        let contained = delegated_cgroup().map(|own| {
            let root = spawn_tree(&mut tree, &mut log);
            let members = TreeContainment::attach(root).expect("attach").members();
            let containment =
                TreeContainment::contain(root).expect("contain the second tree in a cgroup");
            let dir = containment.cgroup_dir().unwrap_or_else(|| {
                panic!(
                    "this host delegates {}, so the Linux tier must have made a cgroup: \
                     {log}",
                    own.display()
                )
            });
            log.line(format!(
                "cgroup-contained tree {root}: {members:?} in {dir:?}"
            ));
            (root, members, containment, dir)
        });
        #[cfg(target_os = "linux")]
        if contained.is_none() {
            log.line(
                "this host delegates no cgroup of its own, so the cgroup backstop cannot be \
                 exercised here; the identity-seed and environment-tag recoveries below are",
            );
        }

        // The descendant that left the tree before the crash.
        let orphan = spawn_tagged_orphan(&mut tree, leases.path(), "tagged", &session_id, &mut log);
        // Another workspace's: same shape, another session id.
        let foreign = spawn_tagged_orphan(
            &mut tree,
            leases.path(),
            "foreign",
            &other_session,
            &mut log,
        );

        // A live process whose pid the lease records with the WRONG start
        // time: the pid the kernel handed to someone else after the crash.
        let mut survivor_command = Command::new(perl());
        survivor_command.args(["-e", "sleep 100000"]);
        let survivor =
            tree.spawn(&mut survivor_command).expect("spawn the recycled-pid survivor").id();
        let survivor_identity =
            crate::lease::ProcessIdentity::of(survivor).expect("the survivor is running");
        log.line(format!("recycled-pid survivor: {survivor_identity:?}"));

        // The lease a SIGKILLed recorder left: its owner is this process's
        // pid with a start time that is not this process's, so it names no
        // live process at all — the owner is dead as far as any sweep can
        // tell, and no live Agent Harbor is mistaken for it.
        let own = crate::lease::ProcessIdentity::current().expect("own identity");
        let dead_owner = crate::lease::ProcessIdentity {
            pid: own.pid,
            start_time: own.start_time.wrapping_add(1),
        };
        assert!(
            !dead_owner.is_alive(),
            "the lease's owner must read as dead"
        );
        let mut lease = crate::lease::SessionLease::new(&session_id, dead_owner);
        lease.tracked_members = vec![
            crate::lease::ProcessIdentity::of(root).expect("the tree root is running"),
            crate::lease::ProcessIdentity {
                pid: survivor_identity.pid,
                start_time: survivor_identity.start_time.wrapping_add(1),
            },
        ];
        // The cgroup the crashed recorder recorded for its second tree. Its
        // pids are deliberately **not** seeds: `cgroup.kill` is the only
        // thing that can reach them.
        #[cfg(target_os = "linux")]
        if let Some((_, _, _, dir)) = contained.as_ref() {
            lease.cgroup_paths = vec![dir.clone()];
        }
        std::fs::write(
            leases.path().join(format!("{session_id}.json")),
            serde_json::to_vec(&lease).expect("serialize the lease"),
        )
        .expect("write the lease");

        let started = Instant::now();
        let report = crate::lease::reap_orphaned_leases_in(leases.path(), Duration::from_secs(60));
        log.line(format!("sweep took {:?}: {report:?}", started.elapsed()));

        assert_eq!(report.leases_seen, 1, "the sweep read the lease: {log}");
        assert_eq!(report.owners_alive, 0, "its owner is gone: {log}");
        assert_eq!(report.reaped, 1, "the lease is reaped: {report:?} {log}");

        // The taken-over tree is dead, setsid grandchild and all.
        assert_tree_dead(root, &tree_members, &mut log);

        // And so is the one only `cgroup.kill` could reach — along with the
        // cgroup directory itself, which a sweep removes once it is empty
        // so the host is not left with a tree of dead cgroups.
        #[cfg(target_os = "linux")]
        if let Some((contained_root, contained_members, containment, dir)) = contained.as_ref() {
            assert_tree_dead(*contained_root, contained_members, &mut log);
            assert!(
                !dir.exists(),
                "the crashed session's cgroup is removed once `cgroup.kill` emptied it \
                 ({}): {log}",
                dir.display()
            );
            // The handle is kept alive until here only so that nothing but
            // the sweep can have removed the cgroup.
            let _ = containment;
        }

        // The reparented, tagged descendant is dead too — found only by its
        // kernel environment.
        assert!(
            poll_until(Instant::now() + Duration::from_secs(10), || terminated(
                orphan
            )),
            "the reparented process tagged with the crashed session must be reaped \
             (pid {orphan}, stat={:?}): {log}",
            ps_stat(orphan)
        );

        // Nothing that is not the crashed session's was touched.
        assert!(
            !terminated(survivor),
            "a live process whose pid a dead member recorded, with a different start time, \
             must survive (pid {survivor}, stat={:?}): {log}",
            ps_stat(survivor)
        );
        assert!(
            !terminated(foreign),
            "another session's tagged orphan must survive (pid {foreign}, stat={:?}): {log}",
            ps_stat(foreign)
        );

        // The lease is gone, so the next `ah` does no work for it — and so
        // is the lock file beside it, which would otherwise be the one thing
        // a finished session left in the directory for ever.
        assert!(
            !leases.path().join(format!("{session_id}.json")).exists(),
            "a reaped lease is removed: {log}"
        );
        assert!(
            !leases.path().join(format!("{session_id}.lock")).exists(),
            "and so is the lock file it was reaped under: {log}"
        );
        let left_behind: Vec<PathBuf> = std::fs::read_dir(leases.path())
            .expect("read the lease directory")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json" || ext == "lock"))
            .collect();
        assert!(
            left_behind.is_empty(),
            "a reaped session leaves nothing in the lease directory: {left_behind:?} {log}"
        );
    }

    /// The `ah` startup budget is a **wall-clock** bound, not a start-work
    /// one: this is the worst case an `ah` invocation pays after a crash.
    ///
    /// `terminate_identified_tree` would otherwise spend
    /// `DEFAULT_GRACEFUL_TIMEOUT + DEFAULT_FORCE_TIMEOUT` (1 s + 1 s) inside
    /// one seed whatever the budget said, which is where the ~1.0–1.1 s a
    /// real reap used to cost came from. Every wait is now clamped to what is
    /// left of the budget, and the signal sequence still runs through to
    /// `SIGKILL`, so a clamped reap leaves a dying tree rather than a frozen
    /// one — and what it could not *observe* it does not claim: the lease is
    /// kept and the next sweep, for which the tree is already gone, removes
    /// it.
    #[test]
    fn the_reap_of_a_live_tree_stays_inside_its_wall_clock_budget() {
        let mut log = TestLog::new("the_reap_of_a_live_tree_stays_inside_its_wall_clock_budget");
        let mut tree = ProcessTree::new("bgproc_reap_budget");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let session_id = format!("ses_budget_{}", std::process::id());
        let path = leases.path().join(format!("{session_id}.json"));

        // The scene of a crash: a live tree whose leaf ignores `SIGTERM`, so
        // only the `SIGKILL` stage can end it, and a lease whose owner is
        // gone.
        let root = spawn_tree(&mut tree, &mut log);
        let members = TreeContainment::attach(root).expect("attach").members();
        let own = crate::lease::ProcessIdentity::current().expect("own identity");
        let mut lease = crate::lease::SessionLease::new(
            &session_id,
            crate::lease::ProcessIdentity {
                pid: own.pid,
                start_time: own.start_time.wrapping_add(1),
            },
        );
        lease.tracked_members =
            vec![crate::lease::ProcessIdentity::of(root).expect("the tree root is running")];
        std::fs::write(&path, serde_json::to_vec(&lease).expect("serialize")).expect("write");

        let started = Instant::now();
        let report = crate::lease::reap_orphaned_leases_in(
            leases.path(),
            ah_background_proc_startup_budget(),
        );
        let elapsed = started.elapsed();
        log.line(format!("startup-budget sweep took {elapsed:?}: {report:?}"));

        let promised = ah_background_proc_startup_budget() + crate::lease::REAP_BUDGET_OVERRUN;
        let bound = promised + MEASUREMENT_NOISE;
        assert!(
            elapsed <= bound,
            "an `ah` invocation that finds a crashed session's lease must cost at most \
             {promised:?} plus {MEASUREMENT_NOISE:?} of measurement noise; this one cost \
             {elapsed:?}: {report:?} {log}"
        );

        // The tree is dead anyway: the clamp shortens the waiting, never the
        // signalling, and `SIGKILL` cannot be blocked or ignored.
        assert_tree_dead(root, &members, &mut log);

        // Whatever the first sweep could not observe, the next one finishes:
        // the lease is removed and nothing is left in the directory.
        let second = crate::lease::reap_orphaned_leases_in(leases.path(), Duration::from_secs(30));
        log.line(format!("second sweep: {second:?}"));
        assert!(
            !path.exists(),
            "the next sweep removes the lease of a tree that is now gone: {second:?} {log}"
        );
    }

    /// What a wall-clock measurement of the sweep carries over the bound the
    /// code promises, on a host that is also running something else.
    ///
    /// The promise is about the sweep: the budget plus the one step in flight
    /// when it expires. The measurement is `Instant::now()` on either side of
    /// that step, taken on a CI runner executing thousands of other tests, so
    /// it also carries however long this thread waited to be scheduled back.
    /// Without an allowance for that the test reports scheduler latency as a
    /// budget violation: 2026-10-30, `Rust tests | aarch64-darwin`,
    /// 1.001628709s against a 1s bound -- a 1.6ms overshoot of a budget the
    /// restricted-`/proc` fix had just brought down from 25.001242198s. What
    /// this test defends is that order of magnitude; a regression to waiting
    /// out a grace period is seconds, not milliseconds, and still fails.
    const MEASUREMENT_NOISE: Duration = Duration::from_millis(500);

    /// `ah_background_proc::STARTUP_REAP_BUDGET`, named here so the bound the
    /// test asserts is the one `ah` actually uses.
    fn ah_background_proc_startup_budget() -> Duration {
        crate::lease::STARTUP_REAP_BUDGET
    }

    /// The environment tag sweep never reaps a process this one descends
    /// from.
    ///
    /// After a recorder crash the agent it launched is itself an orphan
    /// carrying the session's `AH_SESSION_ID`, so the sweep an `ah`
    /// **the agent runs** performs would otherwise find and kill its own
    /// parent — the process waiting for that command's output. The tagged
    /// orphan is left running and reported as a survivor, which keeps the
    /// session's lease for an `ah` that does not descend from it; the same
    /// orphan with nothing claiming to be an ancestor is reaped, so the guard
    /// is what spares it rather than anything else about the scene.
    #[test]
    fn test_the_tag_sweep_never_reaps_a_process_the_sweeper_descends_from() {
        let mut log = TestLog::new("the_tag_sweep_never_reaps_a_process_the_sweeper_descends_from");
        let mut tree = ProcessTree::new("bgproc_tag_ancestor");
        let scratch = tempfile::tempdir().expect("scratch");
        let session_id = format!("ses_ancestor_{}", std::process::id());
        let orphan =
            spawn_tagged_orphan(&mut tree, scratch.path(), "ancestor", &session_id, &mut log);

        // The sweep as an `ah` run *by* that orphan would see the world.
        let mut as_descendant = crate::lease::SweepContext::new(
            Duration::from_secs(30),
            crate::lease::current_boot_id().as_deref(),
        );
        as_descendant.pretend_ancestor(orphan);
        let spared = crate::lease::reap_by_session_tag(&session_id, &as_descendant, || true);
        log.line(format!("sweep from inside the orphan's tree: {spared:?}"));
        assert_eq!(
            spared.terminated, 0,
            "a sweep running inside the orphan's own tree signals nothing: {spared:?} {log}"
        );
        assert!(
            spared.survivors.contains(&orphan),
            "the spared orphan is reported as a survivor, so its lease is kept: {spared:?} {log}"
        );
        assert!(
            !terminated(orphan),
            "the orphan is still running (pid {orphan}, stat={:?}): {log}",
            ps_stat(orphan)
        );

        // The same orphan, swept by an `ah` that does not descend from it.
        let outside = crate::lease::SweepContext::new(
            Duration::from_secs(30),
            crate::lease::current_boot_id().as_deref(),
        );
        let reaped = crate::lease::reap_by_session_tag(&session_id, &outside, || true);
        log.line(format!("sweep from outside the orphan's tree: {reaped:?}"));
        assert!(
            poll_until(Instant::now() + Duration::from_secs(10), || terminated(
                orphan
            )),
            "an `ah` outside the orphan's tree reaps it (pid {orphan}, stat={:?}): \
             {reaped:?} {log}",
            ps_stat(orphan)
        );
    }

    /// The tag sweep reaps an orphan that a child subreaper adopted, not
    /// only one reparented to pid 1 (issue 2026-11-12: under `systemd
    /// --user`, which is a subreaper, every orphan went to it and the sweep,
    /// which looked only at pid 1's children, never saw them).
    ///
    /// This test process makes itself the subreaper
    /// (`prctl(PR_SET_CHILD_SUBREAPER)`), so the orphan is adopted by an
    /// untagged process that is not pid 1 on every Linux host, however the
    /// suite is run. Nextest runs each test in its own process, so the
    /// attribute reaches no other test.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_the_tag_sweep_reaps_an_orphan_a_subreaper_adopted() {
        let mut log = TestLog::new("the_tag_sweep_reaps_an_orphan_a_subreaper_adopted");
        // SAFETY: `prctl(PR_SET_CHILD_SUBREAPER, 1)` only sets an attribute of
        // this process; it reads and writes no memory.
        let set = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
        assert_eq!(
            set,
            0,
            "make this test a subreaper: {}",
            std::io::Error::last_os_error()
        );
        let mut tree = ProcessTree::new("bgproc_tag_subreaper");
        let scratch = tempfile::tempdir().expect("scratch");
        let session_id = format!("ses_subreaper_{}", std::process::id());
        let orphan =
            spawn_tagged_orphan(&mut tree, scratch.path(), "adopted", &session_id, &mut log);
        assert_eq!(
            ps_field(orphan, "ppid="),
            Some(std::process::id()),
            "the orphan was adopted by this test, the subreaper: {log}"
        );

        let sweep = crate::lease::SweepContext::new(
            Duration::from_secs(30),
            crate::lease::current_boot_id().as_deref(),
        );
        let outcome = crate::lease::reap_by_session_tag(&session_id, &sweep, || true);
        log.line(format!("sweep: {outcome:?}"));
        assert!(
            poll_until(Instant::now() + Duration::from_secs(10), || terminated(
                orphan
            )),
            "the orphan the subreaper adopted is reaped (pid {orphan}, stat={:?}): \
             {outcome:?} {log}",
            ps_stat(orphan)
        );
        assert_eq!(
            outcome.terminated, 1,
            "the sweep ended the one orphan: {outcome:?} {log}"
        );
        // Reap the zombie this test adopted.
        // SAFETY: `waitpid` on a child of this process, by its pid.
        unsafe { libc::waitpid(orphan as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) };
    }

    /// The tag sweep's `terminated` count is the number of processes it
    /// ended, not one more.
    ///
    /// `terminate_identified_tree`'s snapshot already begins with the tree's
    /// root, so adding one for the orphan on top of its count reported a
    /// process that was never there. Report-cosmetic, and exactly the kind
    /// of thing nobody notices without an assertion: a single childless
    /// orphan must count as one.
    #[test]
    fn test_the_tag_sweep_counts_each_process_it_ended_once() {
        let mut log = TestLog::new("the_tag_sweep_counts_each_process_it_ended_once");
        let mut tree = ProcessTree::new("bgproc_tag_count");
        let scratch = tempfile::tempdir().expect("scratch");
        let session_id = format!("ses_count_{}", std::process::id());
        let orphan =
            spawn_tagged_orphan(&mut tree, scratch.path(), "counted", &session_id, &mut log);

        let sweep = crate::lease::SweepContext::new(
            Duration::from_secs(30),
            crate::lease::current_boot_id().as_deref(),
        );
        let outcome = crate::lease::reap_by_session_tag(&session_id, &sweep, || true);
        log.line(format!("sweep: {outcome:?}"));
        assert!(
            poll_until(Instant::now() + Duration::from_secs(10), || terminated(
                orphan
            )),
            "the tagged orphan is reaped (pid {orphan}, stat={:?}): {outcome:?} {log}",
            ps_stat(orphan)
        );
        assert_eq!(
            outcome.terminated, 1,
            "one childless orphan is one terminated process, not two: {outcome:?} {log}"
        );
        assert!(
            outcome.survivors.is_empty(),
            "nothing survived: {outcome:?} {log}"
        );
    }

    /// A tag sweep whose lease was rewritten while it scanned signals
    /// nothing.
    ///
    /// A crashed session can be resumed under its own id. The restarted owner
    /// rewrites the lease before it launches anything, and its processes are
    /// tagged with the same id, so a sweep that read the dead owner's lease
    /// and then found the live incarnation's processes would kill a running
    /// session. The sweep asks whether the lease is unchanged after the scan
    /// and before the first signal; here it is told it is not, and the tagged
    /// orphan must still be running afterwards. A second sweep, told the
    /// lease is unchanged, reaps it, so the scene is one the sweep acts on.
    #[test]
    fn test_the_tag_sweep_signals_nothing_once_its_lease_was_rewritten() {
        let mut log = TestLog::new("the_tag_sweep_signals_nothing_once_its_lease_was_rewritten");
        let mut tree = ProcessTree::new("bgproc_tag_superseded");
        let scratch = tempfile::tempdir().expect("scratch");
        let session_id = format!("ses_superseded_{}", std::process::id());
        let orphan =
            spawn_tagged_orphan(&mut tree, scratch.path(), "resumed", &session_id, &mut log);

        let sweep = crate::lease::SweepContext::new(
            Duration::from_secs(30),
            crate::lease::current_boot_id().as_deref(),
        );
        let mut asked = false;
        let superseded = crate::lease::reap_by_session_tag(&session_id, &sweep, || {
            asked = true;
            false
        });
        log.line(format!("sweep with a rewritten lease: {superseded:?}"));
        assert!(
            asked,
            "the sweep asked about its lease once it found a root: {log}"
        );
        assert!(
            superseded.superseded && superseded.terminated == 0,
            "a rewritten lease stops the sweep before any signal: {superseded:?} {log}"
        );
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !terminated(orphan),
            "the live incarnation's process is still running (pid {orphan}, stat={:?}): {log}",
            ps_stat(orphan)
        );

        let reaped = crate::lease::reap_by_session_tag(&session_id, &sweep, || true);
        log.line(format!("sweep with an unchanged lease: {reaped:?}"));
        assert!(
            poll_until(Instant::now() + Duration::from_secs(10), || terminated(
                orphan
            )),
            "with the lease unchanged the orphan is reaped (pid {orphan}, stat={:?}): \
             {reaped:?} {log}",
            ps_stat(orphan)
        );
        assert!(!reaped.superseded, "{reaped:?} {log}");
    }

    /// A **version 1** lease — written before the format carried a boot id —
    /// is acted on rather than refused and kept for ever.
    ///
    /// On a host with no boot id of its own (macOS, whose process start
    /// times are absolute microseconds) a v1 lease is exactly a v2 lease:
    /// `boot_match(None, None)` is this boot, so its owner is probed and its
    /// seeds reaped like any other. Before this it was refused by the
    /// version check, warned about on every sweep for ever, and its
    /// processes never reaped.
    #[test]
    fn test_a_version_one_lease_is_reaped_rather_than_refused() {
        let mut log = TestLog::new("a_version_one_lease_is_reaped_rather_than_refused");
        let mut tree = ProcessTree::new("bgproc_v1_lease");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let session_id = format!("ses_v1_{}", std::process::id());
        let path = leases.path().join(format!("{session_id}.json"));

        let root = spawn_tree(&mut tree, &mut log);
        let member = crate::lease::ProcessIdentity::of(root).expect("the tree root is running");
        let own = crate::lease::ProcessIdentity::current().expect("own identity");
        // A version 1 lease file, exactly as the older build wrote it: no
        // `boot_id` key at all, and `version: 1`.
        let v1 = serde_json::json!({
            "version": 1,
            "session_id": session_id,
            // An owner that is provably gone: this process's pid with a
            // different start time.
            "owner": { "pid": own.pid, "start_time": own.start_time.wrapping_add(1) },
            "cgroup_paths": [],
            "tracked_members": [{ "pid": member.pid, "start_time": member.start_time }],
        });
        std::fs::write(&path, serde_json::to_vec(&v1).expect("serialize")).expect("write");

        let report =
            crate::lease::reap_orphaned_leases_within(leases.path(), Duration::from_secs(30), None);
        log.line(format!("{report:?}"));
        assert_eq!(
            report.unreadable, 0,
            "a version 1 lease is understood, not refused: {report:?} {log}"
        );
        assert_eq!(report.reaped, 1, "it is reaped: {report:?} {log}");
        assert!(
            terminated(root),
            "its tree is ended (pid {root}, stat={:?}): {report:?} {log}",
            ps_stat(root)
        );
        assert!(
            !path.exists(),
            "and the lease file is gone, so no sweep warns about it again: {log}"
        );
    }

    /// The same version 1 lease on a host that **does** have a boot id (a
    /// Linux one, simulated by handing the sweep a boot id this macOS host
    /// does not have).
    ///
    /// There its `(pid, start_time)` seeds cannot be trusted — a
    /// boot-relative start time from before a reboot can match a recycled
    /// pid — so they are never signalled. What still works is what does not
    /// rest on them: the `AH_SESSION_ID` kernel-environment sweep, which
    /// reads a process that is alive right now. The lease is then removed,
    /// because nothing further will ever be possible with it.
    #[test]
    fn test_a_lease_with_no_comparable_boot_id_reaps_only_what_is_boot_independent() {
        let mut log =
            TestLog::new("a_lease_with_no_comparable_boot_id_reaps_only_what_is_boot_independent");
        let mut tree = ProcessTree::new("bgproc_v1_linuxlike");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let scratch = tempfile::tempdir().expect("scratch");
        let session_id = format!("ses_v1_boot_{}", std::process::id());
        let path = leases.path().join(format!("{session_id}.json"));

        // A seed the lease names, still running: it must survive, because
        // its recorded identity cannot be compared across a boot.
        let seed = spawn_tree(&mut tree, &mut log);
        let seed_identity = crate::lease::ProcessIdentity::of(seed).expect("the seed is running");
        // And a tagged orphan of the same session: boot-independent, so it
        // must be reaped.
        let orphan =
            spawn_tagged_orphan(&mut tree, scratch.path(), "v1orphan", &session_id, &mut log);
        let own = crate::lease::ProcessIdentity::current().expect("own identity");

        let v1 = serde_json::json!({
            "version": 1,
            "session_id": session_id,
            "owner": { "pid": own.pid, "start_time": own.start_time.wrapping_add(1) },
            "cgroup_paths": [],
            "tracked_members": [
                { "pid": seed_identity.pid, "start_time": seed_identity.start_time }
            ],
        });
        std::fs::write(&path, serde_json::to_vec(&v1).expect("serialize")).expect("write");

        // The sweep as it runs on a host that has a boot id.
        let report = crate::lease::reap_orphaned_leases_within(
            leases.path(),
            Duration::from_secs(30),
            Some("11111111-1111-1111-1111-111111111111"),
        );
        log.line(format!("{report:?}"));
        assert!(
            poll_until(Instant::now() + Duration::from_secs(10), || terminated(
                orphan
            )),
            "the session-tagged orphan is reaped (pid {orphan}, stat={:?}): {report:?} {log}",
            ps_stat(orphan)
        );
        assert!(
            !terminated(seed),
            "the lease's identity-pinned seed is never signalled without a comparable boot id \
             (pid {seed}, stat={:?}): {report:?} {log}",
            ps_stat(seed)
        );
        assert_eq!(
            report.unreadable, 0,
            "the lease is understood, not refused: {report:?} {log}"
        );
        assert_eq!(
            report.reaped, 1,
            "and it is removed rather than kept for ever: {report:?} {log}"
        );
        assert!(!path.exists(), "the lease file is gone: {log}");
    }

    /// Two `ah` processes sweeping at once never reap the same lease twice:
    /// the lease is held under an exclusive lock while it is reaped, and the
    /// other sweep leaves it alone rather than signalling the same tree.
    #[test]
    fn test_concurrent_sweeps_reap_a_lease_once() {
        let mut log = TestLog::new("concurrent_sweeps_reap_a_lease_once");
        let mut tree = ProcessTree::new("bgproc_concurrent_sweep");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let session_id = format!("ses_concurrent_{}", std::process::id());

        let root = spawn_tree(&mut tree, &mut log);
        let members = TreeContainment::attach(root).expect("attach").members();
        let own = crate::lease::ProcessIdentity::current().expect("own identity");
        let mut lease = crate::lease::SessionLease::new(
            &session_id,
            crate::lease::ProcessIdentity {
                pid: own.pid,
                start_time: own.start_time.wrapping_add(1),
            },
        );
        lease.tracked_members =
            vec![crate::lease::ProcessIdentity::of(root).expect("the tree root is running")];
        std::fs::write(
            leases.path().join(format!("{session_id}.json")),
            serde_json::to_vec(&lease).expect("serialize the lease"),
        )
        .expect("write the lease");

        let dir = leases.path().to_path_buf();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let sweeps: Vec<std::thread::JoinHandle<crate::lease::ReapReport>> = (0..4)
            .map(|_| {
                let dir = dir.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    crate::lease::reap_orphaned_leases_in(&dir, Duration::from_secs(60))
                })
            })
            .collect();
        let reports: Vec<crate::lease::ReapReport> =
            sweeps.into_iter().map(|sweep| sweep.join().expect("sweep thread")).collect();
        log.line(format!("{reports:#?}"));

        let reaped: usize = reports.iter().map(|report| report.reaped).sum();
        assert_eq!(
            reaped, 1,
            "exactly one concurrent sweep reaps the lease: {reports:#?} {log}"
        );
        assert_eq!(
            reports.iter().map(|report| report.unreadable).sum::<usize>(),
            0,
            "a lease another sweep removed is not 'unreadable': {reports:#?} {log}"
        );
        // Whichever sweep won the race, the directory is empty afterwards:
        // the loser that recreated the lock file while taking it cleans up
        // after itself rather than leaving a `.lock` with no lease.
        let left_behind: Vec<PathBuf> = std::fs::read_dir(leases.path())
            .expect("read the lease directory")
            .flatten()
            .map(|entry| entry.path())
            .collect();
        assert!(
            left_behind.is_empty(),
            "concurrent sweeps leave nothing in the lease directory: {left_behind:?} {log}"
        );
        assert_tree_dead(root, &members, &mut log);
    }

    /// A lease whose owner is **alive** is another Agent Harbor's business:
    /// a concurrent sweep reads it, leaves it on disk, and signals nothing in
    /// it.
    #[test]
    fn test_a_live_owners_lease_and_processes_are_left_alone() {
        let mut log = TestLog::new("a_live_owners_lease_and_processes_are_left_alone");
        let mut tree = ProcessTree::new("bgproc_live_owner");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let session_id = format!("ses_live_{}", std::process::id());

        let mut command = Command::new(perl());
        command.args(["-e", "sleep 100000"]);
        let running = tree.spawn(&mut command).expect("spawn a live member").id();
        let mut lease = crate::lease::SessionLease::new(
            &session_id,
            crate::lease::ProcessIdentity::current().expect("own identity"),
        );
        lease.tracked_members =
            vec![crate::lease::ProcessIdentity::of(running).expect("the member is running")];
        let path = leases.path().join(format!("{session_id}.json"));
        std::fs::write(&path, serde_json::to_vec(&lease).expect("serialize")).expect("write");

        let report = crate::lease::reap_orphaned_leases_in(leases.path(), Duration::from_secs(30));
        log.line(format!("{report:?}"));
        assert!(
            !terminated(running),
            "a live owner's process keeps running (pid {running}, stat={:?}): {report:?} {log}",
            ps_stat(running)
        );
        assert_eq!(
            report.owners_alive, 1,
            "the lease is read and left alone: {log}"
        );
        assert_eq!(
            report.processes_terminated, 0,
            "nothing is signalled: {log}"
        );
        assert!(path.exists(), "a live session's lease is kept: {log}");
    }

    /// The watchdog tick's lease refresh (`refresh_lease_members`) keeps up
    /// with a taken-over tree: a descendant forked **after** the takeover is
    /// a seed of the next sweep after one tick, and when the tree expires the
    /// whole of it is terminated, including that descendant after it was
    /// orphaned and reparented away (`specs/Agent-Anti-Halting.md` § "Membership refresh cost").
    #[cfg(target_os = "linux")]
    #[test]
    fn test_the_lease_refresh_follows_forks_and_reparenting_and_expiry_still_terminates() {
        let mut log = TestLog::new("lease_refresh_follows_forks_and_reparenting");
        let mut tree = ProcessTree::new("bgproc_lease_refresh");
        let scratch = tempfile::tempdir().expect("scratch dir");
        let go = scratch.path().join("go");
        let late = scratch.path().join("late");
        let middle = scratch.path().join("middle");
        // The root waits for `go`, then starts a middle shell that starts a
        // `sleep` and records both pids.
        let script = format!(
            "while [ ! -e '{go}' ]; do sleep 0.05; done; \
             sh -c 'echo $$ > \"{middle}\"; sleep 600 & echo $! > \"{late}\"; wait' & wait",
            go = go.display(),
            middle = middle.display(),
            late = late.display(),
        );
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &script]);
        let root = tree.spawn(&mut command).expect("spawn the tree").id();
        let session_id = format!("ses_refresh_{}", std::process::id());
        let journal = crate::lease::LeaseJournal::in_dir(scratch.path(), &session_id)
            .expect("open the journal");
        let mut manager = BackgroundProcessManager::new(
            ManagerConfig::default().with_timeout(Duration::from_secs(600)),
        )
        .with_lease(journal);
        let id = manager
            .take_over(root, "sh -c <late fork>".to_string(), None)
            .expect("take over the tree");
        assert!(manager.cleanup_expired().is_empty(), "{log}");

        // Fork after the takeover; one tick later both are seeds.
        std::fs::write(&go, b"").expect("release the tree");
        let read_pid = |path: &std::path::Path| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(pid) = std::fs::read_to_string(path)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok())
                {
                    return pid;
                }
                assert!(
                    Instant::now() < deadline,
                    "{} never written",
                    path.display()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let middle_pid = read_pid(&middle);
        let late_pid = read_pid(&late);
        let late_identity =
            crate::lease::ProcessIdentity::of(late_pid).expect("the late sleep is running");
        assert!(manager.cleanup_expired().is_empty(), "{log}");
        let tracked = |manager: &BackgroundProcessManager| {
            manager.lease().expect("lease").lease().tracked_members.clone()
        };
        let after_fork = tracked(&manager);
        log.line(format!(
            "middle {middle_pid}, late {late_pid}; tracked after one tick {after_fork:?}"
        ));
        assert!(
            after_fork.contains(&late_identity),
            "a descendant forked after the takeover is a seed after one tick: {log}"
        );
        assert!(
            after_fork.iter().any(|member| member.pid == middle_pid),
            "{log}"
        );

        // Orphan the late `sleep`: its parent exits and it is reparented
        // away from the tree.
        // SAFETY: a process this test's tree started, identity just read.
        unsafe { libc::kill(i32::try_from(middle_pid).expect("pid"), libc::SIGKILL) };
        let deadline = Instant::now() + Duration::from_secs(30);
        while std::fs::read_to_string(format!("/proc/{late_pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().nth(1).map(str::to_owned))
            })
            .is_some_and(|ppid| ppid == middle_pid.to_string())
        {
            assert!(
                Instant::now() < deadline,
                "the late sleep was never reparented: {log}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(manager.cleanup_expired().is_empty(), "{log}");
        // Which tier reaches the orphan: the cgroup where this host delegates
        // one, the remembered identity the tick proved otherwise.
        log.line(format!("delegated cgroup: {:?}", delegated_cgroup()));

        // Expiry still terminates the whole tree, the orphan included.
        manager.get_mut(id).expect("the entry").timeout = Duration::from_millis(1);
        std::thread::sleep(Duration::from_millis(5));
        let removed = manager.cleanup_expired();
        assert_eq!(removed.len(), 1, "the expired tree is removed: {log}");
        assert!(
            !late_identity.is_alive(),
            "the reparented member was terminated with its tree: {log}"
        );
    }

    /// The journal the manager keeps: a taken-over tree's root and members
    /// are in the lease while it runs, and the lease is removed only once
    /// `terminate_all` has proven the tree dead.
    #[test]
    fn test_the_lease_records_a_taken_over_tree_until_it_is_proven_dead() {
        let mut log = TestLog::new("the_lease_records_a_taken_over_tree_until_it_is_proven_dead");
        let mut tree = ProcessTree::new("bgproc_lease_journal");
        let leases = tempfile::tempdir().expect("scratch lease dir");
        let session_id = format!("ses_journal_{}", std::process::id());
        let path = leases.path().join(format!("{session_id}.json"));

        let root = spawn_tree(&mut tree, &mut log);
        let members = TreeContainment::attach(root).expect("attach").members();
        let journal = crate::lease::LeaseJournal::in_dir(leases.path(), &session_id)
            .expect("open the journal");
        assert!(
            path.exists(),
            "a session's lease exists from its start: {log}"
        );
        let mut manager = BackgroundProcessManager::default().with_lease(journal);
        // The kernel-side container directory the tier created, which the
        // crash-recovery sweep's `cgroup.kill` backstop acts on. On Linux
        // that is a real cgroup v2 directory the takeover creates and moves
        // the tree into, asserted below against the host's own;
        // macOS has no cgroups at all, so the takeover there runs under the
        // test tier that reports one — without it the assertion would
        // compare an empty list with an empty list and deleting
        // `record_in_lease`'s cgroup wiring would pass.
        #[cfg(not(target_os = "linux"))]
        let injected = {
            let cgroup = leases.path().join("sys/fs/cgroup/ah.slice/session.scope");
            crate::containment::pretend_cgroup_dir(cgroup)
        };
        manager
            .take_over_as(root, "perl -e <tree>".to_string(), "cmd-journal", None)
            .expect("take over the tree");
        #[cfg(not(target_os = "linux"))]
        drop(injected);

        let recorded: crate::lease::SessionLease =
            serde_json::from_slice(&std::fs::read(&path).expect("read the lease"))
                .expect("parse the lease");
        log.line(format!("lease after the takeover: {recorded:?}"));
        assert!(
            recorded.tracked_members.iter().any(|member| member.pid == root),
            "the taken-over root is a seed of the next sweep: {recorded:?} {log}"
        );
        for member in &members {
            assert!(
                recorded.tracked_members.iter().any(|tracked| tracked.pid == *member),
                "every member the containment saw is a seed: {member} {recorded:?} {log}"
            );
        }
        // And the kernel-side container the tier created: exactly the
        // directory `TreeContainment::cgroup_dir` reported at the takeover,
        // and nothing else.
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            recorded.cgroup_paths,
            vec![leases.path().join("sys/fs/cgroup/ah.slice/session.scope")],
            "the lease records exactly the cgroup directories the containment created: {log}"
        );
        // On Linux the recorded directory is a real one: a child of this
        // session's own cgroup, holding the whole taken-over tree. Where
        // the host delegates no cgroup of its own there is nothing to
        // create and the lease says so rather than naming a path that does
        // not exist — stated, not skipped.
        #[cfg(target_os = "linux")]
        match delegated_cgroup() {
            Some(own) => {
                assert_eq!(
                    recorded.cgroup_paths.len(),
                    1,
                    "this host delegates {} — a probe directory was just created and \
                     removed there — so the takeover must have contained the tree in \
                     exactly one cgroup: {recorded:?} {log}",
                    own.display()
                );
                let cgroup = &recorded.cgroup_paths[0];
                assert!(
                    cgroup.starts_with(&own),
                    "the tree's cgroup is a child of this session's own {}: {} {log}",
                    own.display(),
                    cgroup.display()
                );
                let text =
                    std::fs::read_to_string(cgroup.join("cgroup.procs")).unwrap_or_else(|error| {
                        panic!("read {}/cgroup.procs: {error}: {log}", cgroup.display())
                    });
                let inside: Vec<u32> =
                    text.lines().filter_map(|line| line.trim().parse().ok()).collect();
                log.line(format!("{}: {inside:?}", cgroup.display()));
                assert!(
                    inside.contains(&root),
                    "the taken-over root is inside its cgroup: {inside:?} {log}"
                );
                for member in &members {
                    assert!(
                        inside.contains(member),
                        "every member of the tree is inside its cgroup: {member} \
                         {inside:?} {log}"
                    );
                }
            }
            None => assert!(
                recorded.cgroup_paths.is_empty(),
                "this host delegates no cgroup of its own, so there is none to record: \
                 {recorded:?} {log}"
            ),
        }

        let survivors = manager.terminate_all();
        assert!(
            survivors.is_empty(),
            "the tree is dead: {survivors:?} {log}"
        );
        assert!(
            !path.exists(),
            "the lease is released once the tree is proven dead: {log}"
        );
        assert_tree_dead(root, &members, &mut log);
    }

    /// A process that forks one sleeping child, writes its pid to `$pidfile`,
    /// and once `$go` exists tries to fork 20 more, writing how many forks
    /// succeeded and how many failed with `EAGAIN` (the `pids` controller's
    /// refusal) or anything else to `$result`. Run under a scope with a low
    /// `TasksMax`, the later forks fail only while the scope's limit still
    /// applies to it.
    #[cfg(target_os = "linux")]
    const CAPPED_SCRIPT: &str = r#"
my ($go, $result, $pidfile) = @ARGV;
my $child = fork();
die "fork: $!" unless defined $child;
if ($child == 0) { sleep 100000; exit 0; }
open(my $p, '>', "$pidfile.tmp") or die "pidfile: $!";
print $p "$$\n";
close $p;
rename("$pidfile.tmp", $pidfile) or die "rename: $!";
until (-e $go) { select(undef, undef, undef, 0.05); }
my ($forked, $eagain, $other) = (0, 0, 0);
for (1 .. 20) {
    my $pid = fork();
    if (!defined $pid) { if ($!{EAGAIN}) { $eagain++ } else { $other++ } }
    elsif ($pid == 0) { sleep 100000; exit 0; }
    else { $forked++ }
}
open(my $r, '>', "$result.tmp") or die "result: $!";
print $r "forked=$forked eagain=$eagain other=$other\n";
close $r;
rename("$result.tmp", $result) or die "rename: $!";
sleep 100000;
"#;

    /// The cgroup v2 directory `pid` is in, from `/proc/<pid>/cgroup`.
    #[cfg(target_os = "linux")]
    fn cgroup_of(pid: u32) -> Option<PathBuf> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        let relative = text.lines().find_map(|line| line.strip_prefix("0::"))?;
        Some(PathBuf::from("/sys/fs/cgroup").join(relative.trim().trim_start_matches('/')))
    }

    /// Why this host cannot start a transient user scope, if it cannot.
    #[cfg(target_os = "linux")]
    fn user_scope_unavailable() -> Option<String> {
        let Some(systemd_run) = crate::test_tools::on_path("systemd-run") else {
            return Some("no `systemd-run` on PATH".to_string());
        };
        let probe = Command::new(systemd_run)
            .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
            .stdin(std::process::Stdio::null())
            .reliable_output();
        match probe {
            Ok(output) if output.status.success() => None,
            Ok(output) => Some(format!(
                "`systemd-run --user --scope` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(error) => Some(format!("`systemd-run` cannot be run: {error}")),
        }
    }

    /// Where [`assert_takeover_keeps_the_scope_cap`] starts the capped
    /// process: as the taken-over command itself, or as the child of a shell
    /// that is the command (`sh -c 'systemd-run --scope … ; …'`, as an agent
    /// runs it).
    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug)]
    enum CappedAt {
        Root,
        Child,
    }

    /// Issue #684: an agent that runs a command in
    /// `systemd-run --user --scope -p TasksMax=…` relies on the scope's caps,
    /// and the takeover must not lift them. The command is started in a
    /// scope with a low `TasksMax` and taken over; the capped process must
    /// still be in the scope or a child of it, and forking past the limit
    /// must still fail with `EAGAIN`.
    #[cfg(target_os = "linux")]
    fn assert_takeover_keeps_the_scope_cap(capped_at: CappedAt) {
        let mut log = TestLog::new(&format!("takeover_keeps_the_scope_cap_{capped_at:?}"));
        if let Some(reason) = user_scope_unavailable() {
            ci_skip_tracker::skip_void!(
                format!(
                    "no transient user scope can be started on this host, so there is no \
                     scope cap for the takeover to keep: {reason}"
                )
                .as_str()
            );
        }
        let scratch = tempfile::tempdir().expect("scratch dir");
        let go = scratch.path().join("go");
        let result = scratch.path().join("result");
        let pidfile = scratch.path().join("pid");
        // A file, not `perl -e`: `systemd-run` expands `$` references in
        // the command line it is given, which would rewrite the script.
        let script = scratch.path().join("capped.pl");
        std::fs::write(&script, CAPPED_SCRIPT).expect("write the capped script");
        let systemd_run = crate::test_tools::require_on_path("systemd-run");
        let perl = perl();
        let mut scoped: Vec<std::ffi::OsString> = vec![
            systemd_run.into(),
            "--user".into(),
            "--scope".into(),
            "--quiet".into(),
            "--collect".into(),
            "-p".into(),
            "TasksMax=8".into(),
            "--".into(),
            perl.into(),
            script.into(),
            go.clone().into(),
            result.clone().into(),
            pidfile.clone().into(),
        ];
        let mut command = match capped_at {
            CappedAt::Root => {
                let mut command = Command::new(scoped.remove(0));
                command.args(scoped);
                command
            }
            CappedAt::Child => {
                // `; :` keeps the shell from exec'ing its last command, so
                // the shell is the taken-over root and the scope is its
                // child's.
                let mut command = Command::new(crate::test_tools::require_on_path("sh"));
                command.arg("-c").arg(r#""$@"; :"#).arg("sh").args(scoped);
                command
            }
        };
        let mut tree = ProcessTree::new("bgproc_scope_cap");
        let child = tree.spawn(&mut command).expect("spawn the capped command");
        let root = child.id();
        let up = poll_until(Instant::now() + Duration::from_secs(10), || {
            pidfile.exists()
        });
        assert!(up, "the capped process never started: {log}");
        let text = std::fs::read_to_string(&pidfile).expect("read the pid file");
        let capped: u32 = text
            .trim()
            .parse()
            .unwrap_or_else(|error| panic!("the pid file holds {text:?}: {error} {log}"));
        let scope = cgroup_of(capped).expect("the capped process's cgroup");
        log.line(format!(
            "root {root} in {:?}; capped {capped} in {}",
            cgroup_of(root),
            scope.display()
        ));
        assert!(
            scope.extension().is_some_and(|extension| extension == "scope"),
            "the capped process runs in its transient scope: {} {log}",
            scope.display()
        );
        let members = TreeContainment::attach(root).expect("attach").members();
        let in_scope: Vec<u32> = members
            .iter()
            .copied()
            .filter(|pid| cgroup_of(*pid).is_some_and(|cgroup| cgroup == scope))
            .collect();
        log.line(format!("members {members:?}, in the scope {in_scope:?}"));
        assert!(
            in_scope.contains(&capped),
            "the capped process is a member of the taken-over tree: {members:?} {log}"
        );
        // Whether the takeover can give the tree a cgroup of its own inside
        // the scope, probed the way it would find out.
        let probe = scope.join(format!("ah-scope-probe-{}", std::process::id()));
        let scope_writable = std::fs::create_dir(&probe).is_ok();
        let _ = std::fs::remove_dir(&probe);

        let mut manager = BackgroundProcessManager::default();
        manager
            .take_over(
                root,
                "systemd-run --scope perl -e <capped>".to_string(),
                None,
            )
            .expect("take over the capped command");

        for pid in &in_scope {
            let now = cgroup_of(*pid);
            log.line(format!("after the takeover {pid} is in {now:?}"));
            assert!(
                now.as_ref().is_some_and(|cgroup| cgroup.starts_with(&scope)),
                "the takeover moved {pid} out of the scope it was capped in ({}) to {now:?}: \
                 {log}",
                scope.display()
            );
        }

        // Where the root itself is in the scope and the scope can be given
        // children, the cgroup tier was not skipped: the tree is in a
        // cgroup nested in the scope, so the checks above are not passing
        // for want of a takeover cgroup.
        if matches!(capped_at, CappedAt::Root) && scope_writable {
            let now = cgroup_of(capped);
            assert!(
                now.as_ref().is_some_and(|cgroup| cgroup.parent() == Some(scope.as_path())),
                "the takeover's cgroup is nested in the writable scope {}: {now:?} {log}",
                scope.display()
            );
        }

        std::fs::write(&go, b"").expect("let the capped process fork");
        let reported = poll_until(Instant::now() + Duration::from_secs(10), || result.exists());
        assert!(
            reported,
            "the capped process never reported its forks: {log}"
        );
        let outcome = std::fs::read_to_string(&result).expect("read the result");
        log.line(format!("forks: {outcome}"));
        assert!(
            outcome.contains("other=0") && !outcome.contains("eagain=0"),
            "forking past the scope's TasksMax must still fail with EAGAIN after the \
             takeover: {outcome} {log}"
        );

        let survivors = manager.terminate_all();
        assert!(
            survivors.is_empty(),
            "the tree is dead: {survivors:?} {log}"
        );
    }

    /// The taken-over command is the capped process itself.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_a_takeover_keeps_a_command_inside_the_capped_scope_it_runs_in() {
        assert_takeover_keeps_the_scope_cap(CappedAt::Root);
    }

    /// The taken-over command is a shell, and the capped process its child.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_a_takeover_leaves_a_capped_child_in_its_scope() {
        assert_takeover_keeps_the_scope_cap(CappedAt::Child);
    }

    /// A tree that holds the root of a second takeover: the second takes no
    /// cgroup of its own inside the first's, so session teardown removes the
    /// first's cgroup too and reports no survivors. Nested, the first's
    /// `rmdir` would fail on the second's directory whichever ended first.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_overlapping_takeovers_leave_no_cgroup_behind() {
        let mut log = TestLog::new("overlapping_takeovers_leave_no_cgroup_behind");
        let Some(own) = delegated_cgroup() else {
            ci_skip_tracker::skip_void!(
                "this host delegates no cgroup of its own, so a takeover makes no cgroup to leave \
                 behind"
            );
        };
        let scratch = tempfile::tempdir().expect("scratch dir");
        let pidfile = scratch.path().join("inner");
        let script = scratch.path().join("overlap.pl");
        // The root forks a child that forks a grandchild; the child's pid is
        // the second takeover's root.
        std::fs::write(
            &script,
            r#"my ($pidfile) = @ARGV;
my $child = fork();
die "fork: $!" unless defined $child;
if ($child == 0) {
    my $grandchild = fork();
    die "fork: $!" unless defined $grandchild;
    if ($grandchild == 0) { sleep 100000; exit 0; }
    sleep 100000;
    exit 0;
}
open(my $p, '>', "$pidfile.tmp") or die "pidfile: $!";
print $p "$child\n";
close $p;
rename("$pidfile.tmp", $pidfile) or die "rename: $!";
sleep 100000;
"#,
        )
        .expect("write the script");
        let mut command = Command::new(perl());
        command.arg(&script).arg(&pidfile);
        let mut tree = ProcessTree::new("bgproc_overlap");
        let root = tree.spawn(&mut command).expect("spawn the tree").id();
        let up = poll_until(Instant::now() + Duration::from_secs(10), || {
            pidfile.exists()
        });
        assert!(up, "the tree never reported its child: {log}");
        let inner: u32 = std::fs::read_to_string(&pidfile)
            .expect("read the pid file")
            .trim()
            .parse()
            .expect("a pid");

        let mut manager = BackgroundProcessManager::default();
        manager.take_over(root, "outer".to_string(), None).expect("take over the tree");
        let outer = cgroup_of(root).expect("the root's cgroup");
        manager
            .take_over(inner, "inner".to_string(), None)
            .expect("take over its child");
        let after = cgroup_of(inner).expect("the child's cgroup");
        log.line(format!(
            "own {} outer {} inner {}",
            own.display(),
            outer.display(),
            after.display()
        ));
        assert_eq!(
            outer.parent(),
            Some(own.as_path()),
            "the first takeover made a cgroup in this session's own: {log}"
        );
        assert_eq!(
            after, outer,
            "the second takeover's root stays in the first's cgroup: {log}"
        );

        let survivors = manager.terminate_all();
        let outer_left = outer.exists();
        // Tidy any litter before asserting, so a failure leaves no directory.
        let _ = std::fs::remove_dir(&outer);
        assert!(
            survivors.is_empty() && !outer_left,
            "teardown ends both trees and removes the cgroup: survivors={survivors:?} \
             outer_left={outer_left} {log}"
        );
    }

    /// The id the `[AH-ANTI-HALT]` block printed is the id the `ah agent`
    /// commands take: the manager resolves the command id it was adopted
    /// under, its own registry UUID, and any unique prefix of either — and
    /// refuses an ambiguous prefix rather than acting on the wrong process.
    #[test]
    fn test_the_block_s_command_id_resolves_in_the_manager() {
        let mut manager = BackgroundProcessManager::default();
        let first = manager.register_as(4242, "cargo build".to_string(), "cmd-abc123");
        let second = manager.register_as(4243, "npm install".to_string(), "cmd-abc999");

        assert_eq!(manager.resolve("cmd-abc123").ok(), Some(first));
        assert_eq!(manager.resolve(&first.to_string()).ok(), Some(first));
        assert_eq!(manager.resolve("cmd-abc1").ok(), Some(first));
        assert_eq!(manager.resolve("cmd-abc9").ok(), Some(second));
        assert!(
            matches!(
                manager.resolve("cmd-abc"),
                Err(InteractError::AmbiguousId(_))
            ),
            "an ambiguous prefix is refused, never guessed at"
        );
        assert!(matches!(
            manager.resolve("cmd-nothing"),
            Err(InteractError::Unknown(_))
        ));
        assert!(matches!(
            manager.resolve(""),
            Err(InteractError::Unknown(_))
        ));

        // A plain registration with no command id of its own is still
        // reachable, by the UUID the block would have printed.
        let plain = manager.register(4244, "ssh host".to_string());
        assert_eq!(manager.resolve(&plain.to_string()).ok(), Some(plain));
    }

    // ----- Handing a command to a person (`ah agent ask-user`, AAH-AREQ5) -----

    /// What a command waiting on a person looks like: it prints a
    /// password-style prompt on its terminal, reads one line, echoes it back
    /// as `GOT:<line>` and exits.
    const PROMPT_SCRIPT: &str = "printf 'Password: '; IFS= read -r line; echo \"GOT:$line\"";

    /// Nothing the manager says about a hand-over quotes an inbox item id:
    /// the inbox may give the item another millisecond than the hand-over's
    /// (`specs/Agent-Anti-Halting.md` § "Handing a command to a person"), so
    /// `value` — an item, a list entry, an answer — serializes with no
    /// `item_id` key anywhere in it.
    fn assert_quotes_no_item_id(value: &impl serde::Serialize, log: &TestLog) {
        fn has_item_id(value: &serde_json::Value) -> bool {
            match value {
                serde_json::Value::Object(map) => {
                    map.contains_key("item_id") || map.values().any(has_item_id)
                }
                serde_json::Value::Array(values) => values.iter().any(has_item_id),
                _ => false,
            }
        }
        let wire = serde_json::to_value(value).unwrap_or_default();
        assert!(
            !has_item_id(&wire),
            "no inbox item id is quoted: {wire} {log}"
        );
    }

    /// `answer` (a `handed_back`) names the hand-over that closed by its
    /// command, session and millisecond, on the wire the CLI reads.
    fn assert_names_the_hand_over(
        answer: &crate::ControlAnswer,
        command_id: &str,
        session_id: &str,
        handed_over_at_ms: u64,
        log: &TestLog,
    ) {
        let wire = serde_json::to_value(answer).unwrap_or_default();
        assert_eq!(wire["id"], command_id, "{wire} {log}");
        assert_eq!(wire["session_id"], session_id, "{wire} {log}");
        assert_eq!(wire["handed_over_at_ms"], handed_over_at_ms, "{wire} {log}");
        assert_quotes_no_item_id(answer, log);
    }

    /// Spawn [`PROMPT_SCRIPT`] on a fresh pseudo-terminal whose master the
    /// returned [`TerminalSession`] owns (as the recorder owns a taken-over
    /// command's), and wait until its prompt is on the screen.
    fn spawn_prompt_on_pty(tree: &mut ProcessTree, log: &mut TestLog) -> (u32, TerminalSession) {
        spawn_on_pty(tree, log, PROMPT_SCRIPT, "Password:")
    }

    /// Spawn the shell `script` on a fresh pseudo-terminal whose master the
    /// returned [`TerminalSession`] owns, and wait until `shows` is on its
    /// screen.
    fn spawn_on_pty(
        tree: &mut ProcessTree,
        log: &mut TestLog,
        script: &str,
        shows: &str,
    ) -> (u32, TerminalSession) {
        use std::os::fd::{AsRawFd as _, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        let pty = nix::pty::openpty(None, None).expect("openpty");
        let master: OwnedFd = pty.master;
        let slave: OwnedFd = pty.slave;
        set_cloexec(master.as_raw_fd());
        let slave_fd = slave.as_raw_fd();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        // SAFETY: pre_exec runs in the forked child before exec; it only makes
        // async-signal-safe syscalls (setsid, dup2) on the inherited slave fd.
        unsafe {
            command.pre_exec(move || {
                libc::setsid();
                for target in 0..=2 {
                    if libc::dup2(slave_fd, target) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let pid = tree.spawn(&mut command).expect("spawn the prompting command").id();
        drop(slave);
        let terminal = TerminalSession::new(master, 80, 24, b"").expect("terminal session");
        let prompted = poll_until(Instant::now() + Duration::from_secs(10), || {
            terminal.snapshot(10).recent_output.iter().any(|line| line.contains(shows))
        });
        log.line(format!(
            "pid {pid} screen {:?}",
            terminal.snapshot(10).recent_output
        ));
        assert!(prompted, "the command never showed {shows:?}: {log}");
        (pid, terminal)
    }

    /// Spawn a command with no terminal at all (`sleep`), as one taken over
    /// without one: a person cannot answer it.
    fn spawn_without_terminal(tree: &mut ProcessTree) -> u32 {
        tree.spawn(Command::new("/bin/sh").args(["-c", "sleep 600"]))
            .expect("spawn a command without a terminal")
            .id()
    }

    /// A manager with a `timeout` deadline whose hand-over transitions arrive
    /// on the returned channel.
    fn observed_manager(
        timeout: Duration,
    ) -> (
        BackgroundProcessManager,
        std::sync::mpsc::Receiver<HandoverTransition>,
    ) {
        let (sender, transitions) = std::sync::mpsc::channel();
        let manager = BackgroundProcessManager::new(ManagerConfig::default().with_timeout(timeout))
            .with_handover_observer(Box::new(move |transition| {
                let _ = sender.send(transition);
            }));
        (manager, transitions)
    }

    /// The Verification test named in ICH1 (D2): a taken-over interactive
    /// command with a short timeout survives past it while it is with a
    /// person; after hand-back it is terminated at the timeout, counted from
    /// the hand-back, as before. Control: a command not handed over is
    /// terminated at the timeout. The control has no terminal: since ICH1 D3
    /// a command on a terminal the agent never acted on is handed to a person
    /// at its deadline instead (and this one's `Password:` prompt would be a
    /// secret prompt), which
    /// `secret_prompt_or_timeout_routes_to_a_person_instead_of_killing`
    /// covers.
    ///
    /// Real processes on real pseudo-terminals, and the real watchdog
    /// (`cleanup_expired`, the monitor's sampling tick) driven every 50 ms.
    #[test]
    fn ask_user_suspends_the_deadline_and_hand_back_restores_it() {
        const TIMEOUT: Duration = Duration::from_millis(1000);
        const TICK: Duration = Duration::from_millis(50);
        let mut log = TestLog::new("ask_user_suspends_the_deadline_and_hand_back_restores_it");
        let mut tree = ProcessTree::new("bgproc_ask_user_deadline");
        let (mut manager, transitions) = observed_manager(TIMEOUT);

        let control_pid = spawn_without_terminal(&mut tree);
        let control = manager
            .take_over_as(control_pid, "sleep 600".to_string(), "cmd-control", None)
            .expect("take the control over");
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        let handed = manager
            .take_over_as(
                pid,
                "sudo apt install hello".to_string(),
                "cmd-person",
                Some(terminal),
            )
            .expect("take the command over");
        assert!(manager.set_classification(handed, "interactive"), "{log}");

        // The agent hands it to a person: one call, answered at once.
        let item = manager.ask_user("cmd-person", "ses_ask", None).expect("hand it over");
        log.line(format!("item: {item:?}"));
        // The hand-over names its session, command and millisecond, and no
        // inbox item id: the inbox may give the item another millisecond
        // than this one (`specs/Agent-Anti-Halting.md` § "Handing a command
        // to a person").
        assert_eq!(item.session_id, "ses_ask", "{log}");
        assert_eq!(item.command_id, "cmd-person", "{log}");
        assert_quotes_no_item_id(&item, &log);
        assert_eq!(item.command_line, "sudo apt install hello", "{log}");
        assert_eq!(item.classification.as_deref(), Some("interactive"), "{log}");
        assert_eq!(
            item.reason, "Password:",
            "default reason: the last output line: {log}"
        );
        assert!(
            item.last_output.iter().any(|line| line.contains("Password:")),
            "the item quotes the prompt: {log}"
        );
        assert_eq!(
            transitions.try_recv().ok(),
            Some(HandoverTransition::HandedOver { item: item.clone() }),
            "the recorder learns of the hand-over: {log}"
        );
        let entries = manager.background_entries();
        let entry = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| serde_json::to_value(entry).ok())
                .unwrap_or_default()
        };
        assert_eq!(
            entry("cmd-person").get("with_person_since_ms"),
            Some(&serde_json::json!(item.handed_over_at_ms)),
            "the list says since when it is with a person: {log}"
        );
        assert_quotes_no_item_id(&entry("cmd-person"), &log);
        assert_eq!(
            entry("cmd-control").get("with_person_since_ms"),
            None,
            "{log}"
        );

        // Three timeouts pass under the watchdog. The control is terminated
        // at its timeout; the command with a person is not.
        let started = Instant::now();
        let mut control_ended_after = None;
        while started.elapsed() < TIMEOUT * 3 {
            for removed in manager.cleanup_expired() {
                log.line(format!(
                    "removed {} after {:?}",
                    removed.command_id,
                    started.elapsed()
                ));
                assert_eq!(
                    removed.id, control,
                    "only the command the agent kept may expire; {} was terminated while with \
                     a person: {log}",
                    removed.command_id
                );
                control_ended_after.get_or_insert(started.elapsed());
            }
            std::thread::sleep(TICK);
        }
        let control_ended_after = control_ended_after
            .unwrap_or_else(|| panic!("the control was not terminated at its timeout: {log}"));
        assert!(
            control_ended_after <= TIMEOUT + Duration::from_millis(500),
            "{log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                control_pid
            )),
            "the expired control's process is terminated: {log}"
        );
        assert!(
            manager.is_taken_over(handed),
            "still managed while with a person: {log}"
        );
        assert!(!terminated(pid), "still running while with a person: {log}");

        // The person hands it back: its deadline runs again, from the full
        // timeout. Its old anchor is three timeouts old, so a deadline that
        // was merely un-suspended would fire on the very next tick.
        let (closed, remaining) = manager.hand_back("cmd-person").expect("hand it back");
        let handed_back_at = Instant::now();
        assert_eq!(closed, item, "{log}");
        assert!(
            remaining > TIMEOUT / 2,
            "the full timeout again, not {remaining:?}: {log}"
        );
        assert!(
            matches!(
                transitions.try_recv(),
                Ok(HandoverTransition::HandedBack { item: back, .. }) if back == item
            ),
            "the recorder learns of the hand-back: {log}"
        );
        assert!(manager.cleanup_expired().is_empty(), "{log}");
        assert!(
            manager.is_taken_over(handed),
            "the restarted deadline has not passed: {log}"
        );

        let mut ended_after = None;
        while handed_back_at.elapsed() < TIMEOUT * 5 {
            if manager.cleanup_expired().iter().any(|removed| removed.id == handed) {
                ended_after = Some(handed_back_at.elapsed());
                break;
            }
            std::thread::sleep(TICK);
        }
        log.line(format!("terminated {ended_after:?} after the hand-back"));
        let ended_after = ended_after
            .unwrap_or_else(|| panic!("the handed-back command was never terminated: {log}"));
        assert!(
            ended_after >= TIMEOUT,
            "terminated {ended_after:?} after the hand-back, before its timeout: {log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid)),
            "the handed-back command's process is terminated at its timeout: {log}"
        );
        // The agent's own command expiring is not a person's item.
        assert!(transitions.try_recv().is_err(), "{log}");
    }

    /// sudo's prompt, printed by a test helper (never real sudo).
    const SUDO_SCRIPT: &str =
        "printf '[sudo] password for x: '; IFS= read -r line; echo \"GOT:$line\"; sleep 600";
    /// A prompt a person could answer that is not a secret one; answered, the
    /// command then asks for a password.
    const CONFIRM_THEN_SUDO_SCRIPT: &str = "printf 'Continue? [y/N] '; IFS= read -r line; \
         printf '[sudo] password for x: '; IFS= read -r line; echo \"GOT:$line\"; sleep 600";
    /// A prompt that asks again whatever it is told.
    const CONFIRM_LOOP_SCRIPT: &str =
        "while :; do printf 'Continue? [y/N] '; IFS= read -r line; done";

    /// The Verification test named in ICH1 (D3): the fallback routing of
    /// AAH-AREQ5. A command on a pseudo-terminal that shows a secret prompt,
    /// or that the agent took no action on in its current deadline window,
    /// is handed to a person — with the reason "The agent did not hand it
    /// over" — instead of being terminated, and is alive past its timeout.
    /// A command on a terminal the agent acted on (`send-keys`) has its timer
    /// restarted and reaches a person a full timeout after the keys, not at
    /// its original deadline (since 2026-12-07; it was terminated before).
    /// Control: a command without a terminal is terminated at its timeout.
    /// After a
    /// hand-back, a secret prompt still on the screen is not routed again (the
    /// command is terminated at the restarted deadline), while one printed
    /// after the hand-back is.
    ///
    /// Real processes on real pseudo-terminals, and the real watchdog
    /// (`cleanup_expired`, the monitor's sampling tick) driven every 50 ms.
    /// No mocks.
    #[test]
    fn secret_prompt_or_timeout_routes_to_a_person_instead_of_killing() {
        const TIMEOUT: Duration = Duration::from_millis(3000);
        /// The agent's grace on a secret prompt: half the timeout (at most
        /// 60 s).
        const GRACE: Duration = Duration::from_millis(1500);
        const TICK: Duration = Duration::from_millis(50);
        const REASON: &str = "The agent did not hand it over";
        let mut log =
            TestLog::new("secret_prompt_or_timeout_routes_to_a_person_instead_of_killing");
        let mut tree = ProcessTree::new("bgproc_fallback_routing");
        let (manager, transitions) = observed_manager(TIMEOUT);
        let mut manager = manager.with_session_id("ses_fallback");

        let (sudo_pid, sudo_terminal) =
            spawn_on_pty(&mut tree, &mut log, SUDO_SCRIPT, "[sudo] password for x:");
        let (quiet_pid, quiet_terminal) = spawn_on_pty(
            &mut tree,
            &mut log,
            CONFIRM_THEN_SUDO_SCRIPT,
            "Continue? [y/N]",
        );
        let (acted_pid, acted_terminal) =
            spawn_on_pty(&mut tree, &mut log, CONFIRM_LOOP_SCRIPT, "Continue? [y/N]");
        let bare_pid = spawn_without_terminal(&mut tree);
        // Every deadline is counted from its takeover, so the test's clock
        // starts before the first one: no time below is measured short.
        let started = Instant::now();
        let sudo = manager
            .take_over_as(
                sudo_pid,
                "sudo apt install hello".to_string(),
                "cmd-sudo",
                Some(sudo_terminal),
            )
            .expect("take the sudo command over");
        let quiet = manager
            .take_over_as(
                quiet_pid,
                "./configure".to_string(),
                "cmd-quiet",
                Some(quiet_terminal),
            )
            .expect("take the quiet command over");
        let acted = manager
            .take_over_as(
                acted_pid,
                "./confirm".to_string(),
                "cmd-acted",
                Some(acted_terminal),
            )
            .expect("take the acted-on command over");
        let bare = manager
            .take_over_as(bare_pid, "sleep 600".to_string(), "cmd-bare", None)
            .expect("take the command without a terminal over");
        let names = |key: Uuid| match key {
            key if key == sudo => "cmd-sudo",
            key if key == quiet => "cmd-quiet",
            key if key == acted => "cmd-acted",
            key if key == bare => "cmd-bare",
            _ => "unknown",
        };

        // Phase 1: two timeouts under the watchdog. The agent acts on
        // `cmd-acted` once, a third of a timeout in; nothing else.
        let mut keys_sent_at = None;
        let mut removed_at: Vec<(&str, Duration)> = Vec::new();
        let mut handed_over: Vec<(HandoverItem, Duration)> = Vec::new();
        while started.elapsed() < TIMEOUT * 2 {
            if keys_sent_at.is_none() && started.elapsed() >= TIMEOUT / 3 {
                manager
                    .send_keys(acted, &KeySequence::from_text("n").enter())
                    .expect("the agent answers cmd-acted");
                keys_sent_at = Some(started.elapsed());
            }
            for removed in manager.cleanup_expired() {
                removed_at.push((names(removed.id), started.elapsed()));
            }
            while let Ok(transition) = transitions.try_recv() {
                match transition {
                    HandoverTransition::HandedOver { item } => {
                        handed_over.push((item, started.elapsed()));
                    }
                    other => panic!("phase 1 closed an item: {other:?} {log}"),
                }
            }
            std::thread::sleep(TICK);
        }
        log.line(format!(
            "phase 1: removed {removed_at:?}; handed over {:?}; keys at {keys_sent_at:?}",
            handed_over
                .iter()
                .map(|(item, at)| (item.command_id.clone(), *at))
                .collect::<Vec<_>>()
        ));

        // Anti-vacuity: exactly the three commands a person could answer and
        // the agent did not hand over were routed, each once, with the reason:
        // the secret prompt after its grace, the untouched command at its
        // deadline, and the acted-on one at its restarted deadline.
        let routed: Vec<&str> =
            handed_over.iter().map(|(item, _)| item.command_id.as_str()).collect();
        assert_eq!(
            routed,
            vec!["cmd-sudo", "cmd-quiet", "cmd-acted"],
            "the observer sees exactly the three fallback hand-overs, the secret prompt first \
             and the acted-on command last: {log}"
        );
        for (item, _) in &handed_over {
            assert_eq!(item.reason, REASON, "{log}");
            assert_eq!(item.session_id, "ses_fallback", "{log}");
            assert_quotes_no_item_id(item, &log);
        }
        let (sudo_item, sudo_at) = handed_over[0].clone();
        let (quiet_item, quiet_at) = handed_over[1].clone();
        let (acted_item, acted_routed_at) = handed_over[2].clone();
        assert_eq!(sudo_item.command_line, "sudo apt install hello", "{log}");
        assert!(
            sudo_item.last_output.iter().any(|line| line.contains("[sudo] password for x:")),
            "the item quotes the secret prompt: {log}"
        );
        assert!(
            sudo_at >= GRACE && sudo_at < TIMEOUT,
            "a secret prompt reaches a person after the agent's grace, before the deadline, \
             not at {sudo_at:?}: {log}"
        );
        assert!(
            quiet_item.last_output.iter().any(|line| line.contains("Continue? [y/N]")),
            "{log}"
        );
        assert!(
            quiet_at >= TIMEOUT,
            "a command with no secret prompt reaches a person at its deadline, not at \
             {quiet_at:?}: {log}"
        );

        // The agent's keys restarted cmd-acted's timer: it is left alone at
        // its original deadline and reaches a person at the restarted one, a
        // full timeout after the keys, idle at a non-secret prompt.
        let keys_sent_at = keys_sent_at.unwrap_or_default();
        assert!(
            keys_sent_at > Duration::ZERO && keys_sent_at < TIMEOUT,
            "the agent acted on cmd-acted inside its first window: {log}"
        );
        assert!(
            acted_item.last_output.iter().any(|line| line.contains("Continue? [y/N]")),
            "{log}"
        );
        assert!(
            acted_routed_at >= keys_sent_at + TIMEOUT
                && acted_routed_at <= keys_sent_at + TIMEOUT + TIMEOUT / 2,
            "the acted-on command reaches a person at its restarted deadline, a timeout after \
             the agent's keys, not at {acted_routed_at:?}: {log}"
        );

        // The control was terminated at its deadline, and only it.
        let removed: Vec<&str> = removed_at.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            removed,
            vec!["cmd-bare"],
            "only the command without a terminal is terminated: {log}"
        );
        let at = |name: &str| removed_at.iter().find(|(n, _)| *n == name).map(|(_, at)| *at);
        let bare_at = at("cmd-bare").unwrap_or_default();
        // Up to half a timeout late: the time is taken after the tick's
        // termination sequence returns, on a host that may be busy.
        assert!(
            bare_at >= TIMEOUT && bare_at <= TIMEOUT + TIMEOUT / 2,
            "the command without a terminal is terminated at its timeout, not {bare_at:?}: {log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                bare_pid
            )),
            "pid {bare_pid} is terminated: {log}"
        );
        // The routed commands are alive past their timeout, with a person.
        for (key, pid) in [(sudo, sudo_pid), (quiet, quiet_pid), (acted, acted_pid)] {
            assert!(
                !terminated(pid),
                "{} is alive past its timeout: {log}",
                names(key)
            );
            assert!(manager.with_person(key).is_some(), "{log}");
        }
        let entries = manager.background_entries();
        for (item, _) in &handed_over {
            let entry = entries.iter().find(|entry| entry.id == item.command_id);
            assert_eq!(
                entry.and_then(|entry| entry.with_person_since_ms),
                Some(item.handed_over_at_ms),
                "list-background shows it with a person: {log}"
            );
        }

        // Phase 2: the person hands both back, the secret prompt still on
        // `cmd-sudo`'s screen; the agent answers `cmd-quiet`, which then asks
        // for a password: a new secret prompt.
        manager.hand_back("cmd-sudo").expect("hand cmd-sudo back");
        manager.hand_back("cmd-quiet").expect("hand cmd-quiet back");
        let handed_back_at = Instant::now();
        for _ in 0..2 {
            assert!(
                matches!(
                    transitions.try_recv(),
                    Ok(HandoverTransition::HandedBack { .. })
                ),
                "{log}"
            );
        }
        manager
            .send_keys(quiet, &KeySequence::from_text("y").enter())
            .expect("the agent answers cmd-quiet");
        let mut sudo_removed_at = None;
        let mut again: Vec<(HandoverItem, Duration)> = Vec::new();
        while handed_back_at.elapsed() < TIMEOUT * 2 {
            for removed in manager.cleanup_expired() {
                assert_eq!(removed.id, sudo, "only cmd-sudo may expire now: {log}");
                sudo_removed_at.get_or_insert(handed_back_at.elapsed());
            }
            while let Ok(transition) = transitions.try_recv() {
                match transition {
                    HandoverTransition::HandedOver { item } => {
                        again.push((item, handed_back_at.elapsed()));
                    }
                    other => panic!("phase 2 closed an item: {other:?} {log}"),
                }
            }
            std::thread::sleep(TICK);
        }
        log.line(format!(
            "phase 2: cmd-sudo removed {sudo_removed_at:?}; handed over again {:?}",
            again
                .iter()
                .map(|(item, at)| (item.command_id.clone(), *at))
                .collect::<Vec<_>>()
        ));
        let sudo_removed_at = sudo_removed_at
            .unwrap_or_else(|| panic!("the handed-back cmd-sudo was never terminated: {log}"));
        assert!(
            sudo_removed_at >= TIMEOUT,
            "a secret prompt left on the screen at the hand-back is not routed again: the \
             command is terminated at the restarted deadline, not at {sudo_removed_at:?}: {log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                sudo_pid
            )),
            "{log}"
        );
        assert_eq!(
            again.iter().map(|(item, _)| item.command_id.as_str()).collect::<Vec<_>>(),
            vec!["cmd-quiet"],
            "only the new secret prompt goes back to a person, once: {log}"
        );
        let (quiet_again, quiet_again_at) = again[0].clone();
        assert_eq!(quiet_again.reason, REASON, "{log}");
        assert!(
            quiet_again
                .last_output
                .iter()
                .any(|line| line.contains("[sudo] password for x:")),
            "{log}"
        );
        assert!(
            quiet_again.handed_over_at_ms > quiet_item.handed_over_at_ms,
            "a new hand-over, at a new time: {log}"
        );
        assert!(
            quiet_again_at < TIMEOUT,
            "the new secret prompt reaches a person after the grace, not at the deadline \
             ({quiet_again_at:?}): {log}"
        );
        assert!(!terminated(quiet_pid), "{log}");
        manager.terminate_all();
    }

    /// ICH1 D3 follow-up (2026-12-07): only an agent action in the **current
    /// deadline window** keeps a command from a person. `cmd-early` is
    /// answered by the agent once (`send-keys`), then waits at a non-secret
    /// prompt (`Continue? [y/N]`) with nothing more from the agent: at its
    /// restarted deadline, a full timeout after the keys, it is handed to a
    /// person with the fallback reason and is alive past that deadline — not
    /// terminated because the agent once typed into it. Control: `cmd-kept`,
    /// which the agent keeps answering every half timeout, has its timer
    /// restarted each time and is neither routed nor terminated at its
    /// original deadline or any later one while the agent acts; and
    /// `cmd-early` itself is left alone at its original deadline. A command
    /// without a terminal is still terminated at its deadline.
    ///
    /// Real processes on real pseudo-terminals, and the real watchdog
    /// (`cleanup_expired`, the monitor's sampling tick) driven every 50 ms.
    /// No mocks.
    #[test]
    fn an_agent_action_restarts_the_window_and_idle_after_it_routes_to_a_person() {
        const TIMEOUT: Duration = Duration::from_millis(2000);
        const TICK: Duration = Duration::from_millis(50);
        const REASON: &str = "The agent did not hand it over";
        let mut log = TestLog::new(
            "an_agent_action_restarts_the_window_and_idle_after_it_routes_to_a_person",
        );
        let mut tree = ProcessTree::new("bgproc_deadline_window");
        let (manager, transitions) = observed_manager(TIMEOUT);
        let mut manager = manager.with_session_id("ses_window");

        let (early_pid, early_terminal) =
            spawn_on_pty(&mut tree, &mut log, CONFIRM_LOOP_SCRIPT, "Continue? [y/N]");
        let (kept_pid, kept_terminal) =
            spawn_on_pty(&mut tree, &mut log, CONFIRM_LOOP_SCRIPT, "Continue? [y/N]");
        let bare_pid = spawn_without_terminal(&mut tree);
        let started = Instant::now();
        let early = manager
            .take_over_as(
                early_pid,
                "./confirm --early".to_string(),
                "cmd-early",
                Some(early_terminal),
            )
            .expect("take cmd-early over");
        let kept = manager
            .take_over_as(
                kept_pid,
                "./confirm --kept".to_string(),
                "cmd-kept",
                Some(kept_terminal),
            )
            .expect("take cmd-kept over");
        let bare = manager
            .take_over_as(bare_pid, "sleep 600".to_string(), "cmd-bare", None)
            .expect("take the command without a terminal over");
        let names = |key: Uuid| match key {
            key if key == early => "cmd-early",
            key if key == kept => "cmd-kept",
            key if key == bare => "cmd-bare",
            _ => "unknown",
        };

        // Three timeouts under the watchdog. The agent answers `cmd-early`
        // once, a quarter of a timeout in, and `cmd-kept` every half timeout.
        let mut early_keys_at = None;
        let mut kept_keys_at: Vec<Duration> = Vec::new();
        let mut removed_at: Vec<(&str, Duration)> = Vec::new();
        let mut handed_over: Vec<(HandoverItem, Duration)> = Vec::new();
        while started.elapsed() < TIMEOUT * 3 {
            if early_keys_at.is_none() && started.elapsed() >= TIMEOUT / 4 {
                manager
                    .send_keys(early, &KeySequence::from_text("n").enter())
                    .expect("the agent answers cmd-early");
                early_keys_at = Some(started.elapsed());
            }
            let kept_due = kept_keys_at.last().map_or(TIMEOUT / 4, |last| *last + TIMEOUT / 2);
            if started.elapsed() >= kept_due {
                manager
                    .send_keys(kept, &KeySequence::from_text("n").enter())
                    .expect("the agent answers cmd-kept");
                kept_keys_at.push(started.elapsed());
            }
            for removed in manager.cleanup_expired() {
                removed_at.push((names(removed.id), started.elapsed()));
            }
            while let Ok(transition) = transitions.try_recv() {
                match transition {
                    HandoverTransition::HandedOver { item } => {
                        handed_over.push((item, started.elapsed()));
                    }
                    other => panic!("no item closes here: {other:?} {log}"),
                }
            }
            std::thread::sleep(TICK);
        }
        log.line(format!(
            "removed {removed_at:?}; handed over {:?}; cmd-early keys at {early_keys_at:?}; \
             cmd-kept keys at {kept_keys_at:?}; screen of cmd-early {:?}",
            handed_over
                .iter()
                .map(|(item, at)| (item.command_id.clone(), *at))
                .collect::<Vec<_>>(),
            manager.pty_snapshot(early).map(|snapshot| snapshot.recent_output).ok()
        ));
        let early_keys_at =
            early_keys_at.unwrap_or_else(|| panic!("the agent never answered cmd-early: {log}"));
        assert!(
            early_keys_at < TIMEOUT,
            "the agent acted on cmd-early inside its first window: {log}"
        );
        // Anti-vacuity: the agent kept acting on cmd-kept through all three
        // timeouts, each time inside the window the previous keys opened.
        assert!(
            kept_keys_at.len() >= 5
                && kept_keys_at.windows(2).all(|pair| pair[1] - pair[0] < TIMEOUT),
            "the agent kept answering cmd-kept: {log}"
        );

        // Only the command left idle after the agent's keys reached a person,
        // once, with the fallback reason, a full timeout after the keys.
        let routed: Vec<&str> =
            handed_over.iter().map(|(item, _)| item.command_id.as_str()).collect();
        assert_eq!(
            routed,
            vec!["cmd-early"],
            "only cmd-early, idle for a whole window after the agent's keys, is handed to a \
             person: {log}"
        );
        let (early_item, early_routed_at) = handed_over[0].clone();
        assert_eq!(early_item.reason, REASON, "{log}");
        assert_eq!(early_item.session_id, "ses_window", "{log}");
        assert_eq!(early_item.command_line, "./confirm --early", "{log}");
        assert!(
            early_item.last_output.iter().any(|line| line.contains("Continue? [y/N]")),
            "the item quotes the prompt it waits on: {log}"
        );
        assert_quotes_no_item_id(&early_item, &log);
        assert!(
            early_routed_at >= early_keys_at + TIMEOUT,
            "the agent's keys restarted cmd-early's timer: it is not routed at its original \
             deadline, nor before a full timeout after the keys, but at {early_routed_at:?}: \
             {log}"
        );
        assert!(
            early_routed_at <= early_keys_at + TIMEOUT + TIMEOUT / 2,
            "cmd-early reaches a person at its restarted deadline, not at \
             {early_routed_at:?}: {log}"
        );

        // Only the command without a terminal was terminated, at its deadline.
        assert_eq!(
            removed_at.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            vec!["cmd-bare"],
            "neither command on a terminal is terminated: {log}"
        );
        let bare_at = removed_at[0].1;
        assert!(
            bare_at >= TIMEOUT && bare_at <= TIMEOUT + TIMEOUT / 2,
            "the command without a terminal is terminated at its timeout, not {bare_at:?}: {log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                bare_pid
            )),
            "the command without a terminal is terminated: {log}"
        );

        // cmd-early is alive past its deadline, with a person; cmd-kept is
        // alive and still the agent's.
        assert!(
            !terminated(early_pid),
            "cmd-early is alive past its deadline: {log}"
        );
        assert_eq!(
            manager.with_person(early).map(|item| item.handed_over_at_ms),
            Some(early_item.handed_over_at_ms),
            "{log}"
        );
        assert!(!terminated(kept_pid), "cmd-kept is alive: {log}");
        assert!(
            manager.with_person(kept).is_none(),
            "cmd-kept is still the agent's: {log}"
        );
        manager.terminate_all();
    }

    /// ICH1 D3 follow-up 2 (2026-12-08): after a hand-back the deadline
    /// routes a command to a person **again** when the agent took no action
    /// in the window, bounded by progress — unless the **same prompt** is
    /// still on the screen, i.e. the command's terminal wrote nothing since
    /// the hand-back (its byte counter at the hand-back). Both commands loop
    /// on `Continue? [y/N]`; the agent hands both to a person and the person
    /// hands both back. The agent answers `cmd-new` once, so it prints a new
    /// `Continue? [y/N]` (the same text, new output), then leaves it idle for
    /// a full window: at the deadline its keys restarted it is handed to a
    /// person again, with the fallback reason and a new hand-over time, and
    /// is alive. `cmd-same` gets nothing: the prompt the person handed back is
    /// still the screen at its restarted deadline, so it is terminated there,
    /// not routed, and its process is dead.
    ///
    /// Real processes on real pseudo-terminals, and the real watchdog
    /// (`cleanup_expired`, the monitor's sampling tick) driven every 50 ms.
    /// No mocks.
    #[test]
    fn after_a_hand_back_a_new_prompt_routes_again_and_the_same_prompt_is_terminated() {
        const TIMEOUT: Duration = Duration::from_millis(2000);
        const TICK: Duration = Duration::from_millis(50);
        const REASON: &str = "The agent did not hand it over";
        let mut log = TestLog::new(
            "after_a_hand_back_a_new_prompt_routes_again_and_the_same_prompt_is_terminated",
        );
        let mut tree = ProcessTree::new("bgproc_reroute_after_hand_back");
        let (manager, transitions) = observed_manager(TIMEOUT);
        let mut manager = manager.with_session_id("ses_reroute");

        let (new_pid, new_terminal) =
            spawn_on_pty(&mut tree, &mut log, CONFIRM_LOOP_SCRIPT, "Continue? [y/N]");
        let (same_pid, same_terminal) =
            spawn_on_pty(&mut tree, &mut log, CONFIRM_LOOP_SCRIPT, "Continue? [y/N]");
        let new = manager
            .take_over_as(
                new_pid,
                "./confirm --new".to_string(),
                "cmd-new",
                Some(new_terminal),
            )
            .expect("take cmd-new over");
        let same = manager
            .take_over_as(
                same_pid,
                "./confirm --same".to_string(),
                "cmd-same",
                Some(same_terminal),
            )
            .expect("take cmd-same over");
        let names = |key: Uuid| match key {
            key if key == new => "cmd-new",
            key if key == same => "cmd-same",
            _ => "unknown",
        };
        let id_of = |transition: &HandoverTransition| match transition {
            HandoverTransition::HandedOver { item } => format!("over:{}", item.command_id),
            HandoverTransition::HandedBack { item, .. } => format!("back:{}", item.command_id),
            other => format!("other:{other:?}"),
        };

        // The agent hands both to a person; the person hands both back, with
        // `Continue? [y/N]` on each screen.
        let new_first = manager
            .ask_user("cmd-new", "ses_reroute", Some("Your call"))
            .expect("hand cmd-new over");
        manager
            .ask_user("cmd-same", "ses_reroute", Some("Your call"))
            .expect("hand cmd-same over");
        manager.hand_back("cmd-new").expect("hand cmd-new back");
        manager.hand_back("cmd-same").expect("hand cmd-same back");
        let handed_back_at = Instant::now();
        let mut seen: Vec<String> = Vec::new();
        while let Ok(transition) = transitions.try_recv() {
            seen.push(id_of(&transition));
        }
        assert_eq!(
            seen,
            vec![
                "over:cmd-new",
                "over:cmd-same",
                "back:cmd-new",
                "back:cmd-same"
            ],
            "{log}"
        );

        // The agent answers cmd-new once: it asks `Continue? [y/N]` again.
        manager
            .send_keys(new, &KeySequence::from_text("n").enter())
            .expect("the agent answers cmd-new");
        let keys_sent_at = handed_back_at.elapsed();

        // Three timeouts under the watchdog, the agent idle.
        let mut removed_at: Vec<(&str, Duration)> = Vec::new();
        let mut transitions_seen: Vec<String> = Vec::new();
        let mut handed_over: Vec<(HandoverItem, Duration)> = Vec::new();
        while handed_back_at.elapsed() < TIMEOUT * 3 {
            for removed in manager.cleanup_expired() {
                removed_at.push((names(removed.id), handed_back_at.elapsed()));
            }
            while let Ok(transition) = transitions.try_recv() {
                transitions_seen.push(id_of(&transition));
                if let HandoverTransition::HandedOver { item } = transition {
                    handed_over.push((item, handed_back_at.elapsed()));
                }
            }
            std::thread::sleep(TICK);
        }
        log.line(format!(
            "after the hand-back: removed {removed_at:?}; transitions {transitions_seen:?}; \
             handed over at {:?}; cmd-new keys at {keys_sent_at:?}",
            handed_over.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        ));

        // Anti-vacuity: exactly one transition, cmd-new back to a person.
        assert_eq!(
            transitions_seen,
            vec!["over:cmd-new"],
            "only cmd-new, which printed a new prompt after the hand-back, goes back to a \
             person, once: {log}"
        );
        let (again, again_at) = handed_over[0].clone();
        assert_eq!(again.reason, REASON, "{log}");
        assert_eq!(again.session_id, "ses_reroute", "{log}");
        assert_eq!(again.command_line, "./confirm --new", "{log}");
        assert!(
            again.last_output.iter().any(|line| line.contains("Continue? [y/N]")),
            "the item quotes the prompt it waits on: {log}"
        );
        assert_quotes_no_item_id(&again, &log);
        assert!(
            again.handed_over_at_ms > new_first.handed_over_at_ms,
            "a new hand-over, at a new time: {log}"
        );
        assert!(
            again_at >= keys_sent_at + TIMEOUT && again_at <= keys_sent_at + TIMEOUT + TIMEOUT / 2,
            "cmd-new reaches a person again at the deadline its keys restarted, not at \
             {again_at:?}: {log}"
        );
        assert!(
            !terminated(new_pid),
            "cmd-new is alive past its deadline: {log}"
        );
        assert_eq!(
            manager.with_person(new).map(|item| item.handed_over_at_ms),
            Some(again.handed_over_at_ms),
            "{log}"
        );

        // The bound: cmd-same, its screen unchanged since the hand-back, is
        // terminated at its restarted deadline and not routed.
        assert_eq!(
            removed_at.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            vec!["cmd-same"],
            "only cmd-same, the prompt the person handed back still on its screen, is \
             terminated: {log}"
        );
        let same_at = removed_at[0].1;
        assert!(
            same_at >= TIMEOUT && same_at <= TIMEOUT + TIMEOUT / 2,
            "cmd-same is terminated at its restarted deadline, not {same_at:?}: {log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                same_pid
            )),
            "cmd-same's process is terminated: {log}"
        );
        assert!(manager.with_person(same).is_none(), "{log}");
        manager.terminate_all();
    }

    /// Every refusal of `ask-user` and `hand-back` is distinct, both from the
    /// manager and as the control endpoint answers it — the codes the CLI
    /// maps to exit statuses: an unknown id, an ambiguous one, an ended
    /// command, a command without a terminal (taken over without one, or
    /// merely registered), a second `ask-user` on a command already with a
    /// person, and a `hand-back` of a command that is not with one.
    #[test]
    fn ask_user_and_hand_back_refusals_are_distinct() {
        use crate::control::{ControlAnswer, ControlOp};
        use crate::handover::HandoverRefusal;

        let mut log = TestLog::new("ask_user_and_hand_back_refusals_are_distinct");
        let mut tree = ProcessTree::new("bgproc_ask_user_refusals");
        let (mut manager, transitions) = observed_manager(Duration::from_secs(300));
        let ask = |manager: &mut BackgroundProcessManager, id: &str| {
            manager.answer_control(
                "ses_refusals",
                ControlOp::AskUser {
                    id: id.to_string(),
                    reason: Some("the user's password".to_string()),
                },
            )
        };
        let refusal = |answer: &ControlAnswer| match answer {
            ControlAnswer::HandoverRefused { refusal, .. } => Some(*refusal),
            _ => None,
        };

        // Unknown.
        let answer = ask(&mut manager, "cmd-nope");
        assert_eq!(
            refusal(&answer),
            Some(HandoverRefusal::Unknown),
            "{answer:?} {log}"
        );

        // A tree taken over without a terminal, and a plain registration.
        let mut sleeper = Command::new(crate::test_tools::require_on_path("sleep"));
        sleeper.arg("1000");
        let sleeper = tree.spawn(&mut sleeper).expect("spawn sleep").id();
        manager
            .take_over_as(sleeper, "sleep 1000".to_string(), "cmd-a-no-terminal", None)
            .expect("take sleep over");
        manager.register_as(4242, "ssh host".to_string(), "cmd-registered");
        // A pipe-backed command: it has a screen and an input, but no tty
        // for a `sudo` or `ssh` prompt, and no PTY stream for the card.
        let mut piped = Command::new("/bin/sh");
        piped
            .args(["-c", PROMPT_SCRIPT])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let piped = tree.spawn(&mut piped).expect("spawn the pipe-backed command");
        let piped_pid = piped.id();
        let piped_stdin = piped.stdin.take().map(std::os::fd::OwnedFd::from);
        let piped_stdout = piped.stdout.take().map(std::os::fd::OwnedFd::from).expect("stdout");
        let pipes =
            TerminalSession::from_pipes(piped_stdin, vec![piped_stdout], piped_pid, 80, 24, b"")
                .expect("pipe-backed session");
        assert!(!pipes.is_terminal(), "{log}");
        manager
            .take_over_as(
                piped_pid,
                "sudo -S true".to_string(),
                "cmd-pipe",
                Some(pipes),
            )
            .expect("take the pipe-backed command over");
        for id in ["cmd-a-no-terminal", "cmd-registered", "cmd-pipe"] {
            let answer = ask(&mut manager, id);
            assert_eq!(
                refusal(&answer),
                Some(HandoverRefusal::NoTerminal),
                "{id}: {answer:?} {log}"
            );
        }

        // A command already with a person: the second ask-user is refused,
        // naming the open item, and opens no second one.
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        manager
            .take_over_as(
                pid,
                "gpg --gen-key".to_string(),
                "cmd-a-person",
                Some(terminal),
            )
            .expect("take over");
        let first = match ask(&mut manager, "cmd-a-person") {
            ControlAnswer::HandedToPerson { id, item } => {
                assert_eq!(id, "cmd-a-person", "{log}");
                assert_eq!(item.reason, "the user's password", "{log}");
                assert_eq!(item.session_id, "ses_refusals", "{log}");
                assert_quotes_no_item_id(&item, &log);
                item
            }
            other => panic!("the first ask-user is answered with the item: {other:?} {log}"),
        };
        match ask(&mut manager, "cmd-a-person") {
            ControlAnswer::HandoverRefused {
                refusal: HandoverRefusal::AlreadyWithPerson,
                message,
            } => assert!(
                // It names the command, its session and since when it is
                // with a person; never an inbox item id.
                message.contains("cmd-a-person")
                    && message.contains("ses_refusals")
                    && message.contains(&first.handed_over_at_ms.to_string())
                    && !message.contains("inbox item")
                    && !message.contains("ses_refusals@"),
                "{message} {log}"
            ),
            other => panic!("a second ask-user must be refused: {other:?} {log}"),
        }
        assert!(
            matches!(
                transitions.try_recv(),
                Ok(HandoverTransition::HandedOver { .. })
            ),
            "{log}"
        );
        assert!(transitions.try_recv().is_err(), "one item, not two: {log}");

        // Two commands of the session handed over back to back — in the same
        // millisecond more often than not — are recorded at distinct
        // milliseconds.
        let (pid_b, terminal_b) = spawn_prompt_on_pty(&mut tree, &mut log);
        manager
            .take_over_as(
                pid_b,
                "ssh host".to_string(),
                "cmd-b-person",
                Some(terminal_b),
            )
            .expect("take over");
        let (pid_c, terminal_c) = spawn_prompt_on_pty(&mut tree, &mut log);
        manager
            .take_over_as(
                pid_c,
                "ssh other".to_string(),
                "cmd-c-person",
                Some(terminal_c),
            )
            .expect("take over");
        let second = manager.ask_user("cmd-b-person", "ses_refusals", None).expect("hand over");
        let third = manager.ask_user("cmd-c-person", "ses_refusals", None).expect("hand over");
        log.line(format!(
            "hand-overs at {} {} {}",
            first.handed_over_at_ms, second.handed_over_at_ms, third.handed_over_at_ms
        ));
        assert!(
            first.handed_over_at_ms < second.handed_over_at_ms
                && second.handed_over_at_ms < third.handed_over_at_ms,
            "{log}"
        );
        for (item, command) in [(&second, "cmd-b-person"), (&third, "cmd-c-person")] {
            assert_eq!(item.session_id, "ses_refusals", "{log}");
            assert_eq!(item.command_id, command, "{log}");
            assert_quotes_no_item_id(item, &log);
        }
        let _ = transitions.try_iter().count();

        // Ambiguous: `cmd-a` is a prefix of two.
        let answer = ask(&mut manager, "cmd-a");
        assert_eq!(
            refusal(&answer),
            Some(HandoverRefusal::Ambiguous),
            "{answer:?} {log}"
        );

        // Ended: the command answered its prompt and exited (the watchdog
        // has not removed it yet).
        let (ended_pid, ended_terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        let ended = manager
            .take_over_as(
                ended_pid,
                "ssh-add".to_string(),
                "cmd-ended",
                Some(ended_terminal),
            )
            .expect("take over");
        manager
            .send_keys(ended, &KeySequence::from_text("x").enter())
            .expect("answer it");
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                ended_pid
            )),
            "{log}"
        );
        let answer = ask(&mut manager, "cmd-ended");
        assert_eq!(
            refusal(&answer),
            Some(HandoverRefusal::Ended),
            "{answer:?} {log}"
        );

        // hand-back: of a command that is not with a person, and of nothing.
        for (id, expected) in [
            ("cmd-a-no-terminal", HandoverRefusal::NotWithPerson),
            ("cmd-nope", HandoverRefusal::Unknown),
        ] {
            let answer =
                manager.answer_control("ses_refusals", ControlOp::HandBack { id: id.to_string() });
            assert_eq!(refusal(&answer), Some(expected), "{id}: {answer:?} {log}");
        }
        // And of the one that is: answered with the restarted deadline.
        let answer = manager.answer_control(
            "ses_refusals",
            ControlOp::HandBack {
                id: "cmd-a-person".to_string(),
            },
        );
        assert!(
            matches!(
                &answer,
                ControlAnswer::HandedBack { auto_terminate_in_secs, .. }
                    if *auto_terminate_in_secs >= 299
            ),
            "{answer:?} {log}"
        );
        assert_names_the_hand_over(
            &answer,
            "cmd-a-person",
            "ses_refusals",
            first.handed_over_at_ms,
            &log,
        );
        let _ = manager.terminate_all();
    }

    /// A command that ends while with a person closes its item exactly once:
    /// by itself (the person answered it; the watchdog notices on its next
    /// tick, with the last output), or terminated by Agent Harbor (`kill`,
    /// session end).
    #[test]
    fn a_command_ending_with_a_person_closes_its_item_once() {
        let mut log = TestLog::new("a_command_ending_with_a_person_closes_its_item_once");
        let mut tree = ProcessTree::new("bgproc_ask_user_end");
        let (mut manager, transitions) = observed_manager(Duration::from_secs(300));

        // The person answers the prompt; the command exits by itself.
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        let answered = manager
            .take_over_as(pid, "sudo true".to_string(), "cmd-answered", Some(terminal))
            .expect("take over");
        let item = manager.ask_user("cmd-answered", "ses_end", None).expect("hand over");
        manager
            .send_keys(answered, &KeySequence::from_text("hunter2").enter())
            .expect("the person types");
        let echoed = poll_until(Instant::now() + Duration::from_secs(5), || {
            manager.pty_snapshot(answered).is_ok_and(|snapshot| {
                snapshot.recent_output.iter().any(|l| l.contains("GOT:hunter2"))
            })
        });
        assert!(echoed, "{log}");
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid)),
            "{log}"
        );
        assert!(
            manager.cleanup_expired().is_empty(),
            "an exit is not an expiry: {log}"
        );
        assert!(!manager.is_taken_over(answered), "{log}");
        assert!(manager.get(answered).is_none(), "{log}");
        let transitions_now: Vec<HandoverTransition> = transitions.try_iter().collect();
        log.line(format!("{transitions_now:?}"));
        match transitions_now.as_slice() {
            [
                HandoverTransition::HandedOver { item: over },
                HandoverTransition::Ended {
                    item: ended,
                    terminated,
                    last_output,
                    ..
                },
            ] => {
                assert_eq!(over, &item, "{log}");
                assert_eq!(ended, &item, "{log}");
                assert!(!terminated, "it exited by itself: {log}");
                assert!(
                    last_output.iter().any(|line| line.contains("GOT:hunter2")),
                    "the last output at its end: {log}"
                );
            }
            other => panic!("expected the hand-over and its end, got {other:?}: {log}"),
        }
        assert!(manager.cleanup_expired().is_empty(), "{log}");
        assert!(transitions.try_recv().is_err(), "closed once: {log}");

        // Killed while with a person, and with a person at session end.
        for (command_id, end) in [("cmd-killed", "kill"), ("cmd-session-end", "terminate_all")] {
            let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
            let key = manager
                .take_over_as(pid, "passwd".to_string(), command_id, Some(terminal))
                .expect("take over");
            let item = manager.ask_user(command_id, "ses_end", None).expect("hand over");
            if end == "kill" {
                assert!(
                    manager.kill_taken_over(key).expect("kill").is_empty(),
                    "{log}"
                );
            } else {
                assert!(manager.terminate_all().is_empty(), "{log}");
            }
            let seen: Vec<HandoverTransition> = transitions.try_iter().collect();
            assert!(
                matches!(
                    seen.as_slice(),
                    [
                        HandoverTransition::HandedOver { .. },
                        HandoverTransition::Ended { item: ended, terminated: true, .. },
                    ] if *ended == item
                ),
                "{end}: {seen:?} {log}"
            );
            assert!(
                poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid)),
                "{end}: {log}"
            );
        }
    }

    /// ICH1 D5: the end of a command with a person carries the exit its owner
    /// reported (`record_exit`, by the root's pid). An owner that reports
    /// exits gets a grace for the report to arrive after the tree is gone:
    /// the item stays open until the exit is recorded, and closes without one
    /// only once [`EXIT_REPORT_GRACE`] has passed. Real processes on real
    /// pseudo-terminals.
    #[test]
    fn a_reported_exit_closes_a_command_with_a_person_with_it() {
        use crate::handover::{CommandExit, EXIT_REPORT_GRACE};
        let mut log = TestLog::new("a_reported_exit_closes_a_command_with_a_person_with_it");
        let mut tree = ProcessTree::new("bgproc_record_exit");
        let (manager, transitions) = observed_manager(Duration::from_secs(300));
        let mut manager = manager.with_exit_reports();

        fn answered_command(
            manager: &mut BackgroundProcessManager,
            tree: &mut ProcessTree,
            log: &mut TestLog,
            id: &str,
        ) -> u32 {
            let (pid, terminal) = spawn_prompt_on_pty(tree, log);
            let key = manager
                .take_over_as(pid, "sudo true".to_string(), id, Some(terminal))
                .expect("take over");
            manager.ask_user(id, "ses_exit", None).expect("hand over");
            manager
                .send_keys(key, &KeySequence::from_text("hunter2").enter())
                .expect("the person types");
            assert!(
                poll_until(Instant::now() + Duration::from_secs(5), || terminated(pid)),
                "{id} exits once answered: {log}"
            );
            pid
        }

        // Reported: the item waits for the exit, then closes with it.
        let pid = answered_command(&mut manager, &mut tree, &mut log, "cmd-reported");
        assert!(manager.cleanup_expired().is_empty());
        let seen: Vec<HandoverTransition> = transitions.try_iter().collect();
        assert!(
            matches!(seen.as_slice(), [HandoverTransition::HandedOver { .. }]),
            "the tree is gone but no exit is recorded yet: the item stays open: {seen:?} {log}"
        );
        assert!(
            !manager.record_exit(pid + 1_000_000, CommandExit::Code(9)),
            "{log}"
        );
        assert!(manager.record_exit(pid, CommandExit::Code(3)), "{log}");
        assert!(manager.cleanup_expired().is_empty());
        let seen: Vec<HandoverTransition> = transitions.try_iter().collect();
        match seen.as_slice() {
            [
                HandoverTransition::Ended {
                    exit, terminated, ..
                },
            ] => {
                assert_eq!(*exit, Some(CommandExit::Code(3)), "{log}");
                assert!(!terminated, "it ended by itself: {log}");
            }
            other => panic!("the end, with the reported exit: {other:?} {log}"),
        }

        // Never reported: closed without an exit once the grace has passed,
        // and not before.
        let _ = answered_command(&mut manager, &mut tree, &mut log, "cmd-unreported");
        let gone = Instant::now();
        let mut ended = Vec::new();
        while ended.is_empty() && gone.elapsed() < EXIT_REPORT_GRACE * 3 {
            assert!(manager.cleanup_expired().is_empty());
            ended = transitions
                .try_iter()
                .filter(|transition| matches!(transition, HandoverTransition::Ended { .. }))
                .collect();
            std::thread::sleep(Duration::from_millis(50));
        }
        let waited = gone.elapsed();
        match ended.as_slice() {
            [
                HandoverTransition::Ended {
                    exit, terminated, ..
                },
            ] => {
                assert_eq!(*exit, None, "{log}");
                assert!(!terminated, "{log}");
                assert!(
                    waited >= EXIT_REPORT_GRACE,
                    "closed only after the grace ({waited:?}): {log}"
                );
            }
            other => panic!("the unreported end after the grace: {other:?} {log}"),
        }
    }

    /// A wait status reads as an exit code or a signal, never both.
    #[test]
    fn a_wait_status_is_an_exit_code_or_a_signal() {
        use crate::handover::CommandExit;
        assert_eq!(
            CommandExit::from_wait_status(3 << 8),
            Some(CommandExit::Code(3))
        );
        assert_eq!(CommandExit::from_wait_status(0), Some(CommandExit::Code(0)));
        let killed = CommandExit::from_wait_status(libc::SIGTERM);
        assert_eq!(killed, Some(CommandExit::Signal(libc::SIGTERM)));
        assert_eq!(killed.and_then(CommandExit::signal_name), Some("SIGTERM"));
        assert_eq!(killed.and_then(CommandExit::code), None);
        assert_eq!(CommandExit::Code(3).signal_name(), None);
    }

    /// `ask-user` and `hand-back` over the real control socket, against a
    /// real manager: one request each, answered at once (the hand-over does
    /// not wait for the person), with the item id in the answer.
    #[test]
    fn ask_user_and_hand_back_over_the_control_socket() {
        use crate::control::{BackgroundControl, ControlAnswer, ControlEndpoint, ControlOp};
        use std::sync::{Arc, Mutex};

        struct Managed(Mutex<BackgroundProcessManager>);
        impl BackgroundControl for Managed {
            fn answer(&self, op: ControlOp) -> ControlAnswer {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .answer_control("ses_socket", op)
            }
        }

        let mut log = TestLog::new("ask_user_and_hand_back_over_the_control_socket");
        let mut tree = ProcessTree::new("bgproc_ask_user_socket");
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        let mut manager = BackgroundProcessManager::default();
        manager
            .take_over_as(pid, "npm init".to_string(), "cmd-socket", Some(terminal))
            .expect("take over");
        let handler = Arc::new(Managed(Mutex::new(manager)));
        let dir = tempfile::tempdir().expect("scratch");
        let endpoint =
            ControlEndpoint::bind_in(dir.path(), "ses_socket", handler.clone()).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();

        let asked = Instant::now();
        let answer = crate::control::request(
            &socket,
            ControlOp::AskUser {
                id: "cmd-sock".to_string(),
                reason: Some("npm asks for the package name".to_string()),
            },
        )
        .expect("the recorder answers");
        let took = asked.elapsed();
        log.line(format!("{answer:?} in {took:?}"));
        let handed_over_at_ms = match answer {
            ControlAnswer::HandedToPerson { id, item } => {
                assert_eq!(id, "cmd-socket", "the prefix resolves: {log}");
                assert_eq!(item.reason, "npm asks for the package name", "{log}");
                assert_eq!(item.session_id, "ses_socket", "{log}");
                assert_quotes_no_item_id(&item, &log);
                item.handed_over_at_ms
            }
            other => panic!("ask-user is answered with the item: {other:?} {log}"),
        };
        assert!(
            took < Duration::from_secs(2),
            "answered at once, not after {took:?}: {log}"
        );

        let listed = crate::control::request(&socket, ControlOp::ListBackground {})
            .expect("the recorder answers");
        let listed_wire = serde_json::to_value(&listed).unwrap_or_default();
        assert_eq!(
            listed_wire["processes"][0].get("with_person_since_ms"),
            Some(&serde_json::json!(handed_over_at_ms)),
            "{listed:?} {log}"
        );
        assert_quotes_no_item_id(&listed_wire, &log);

        let answer = crate::control::request(
            &socket,
            ControlOp::HandBack {
                id: "cmd-socket".to_string(),
            },
        )
        .expect("the recorder answers");
        assert!(
            matches!(&answer, ControlAnswer::HandedBack { .. }),
            "{answer:?} {log}"
        );
        assert_names_the_hand_over(&answer, "cmd-socket", "ses_socket", handed_over_at_ms, &log);
        drop(endpoint);
        let _ = handler
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .terminate_all();
    }

    /// ICH1 D6: the person's operations (the inbox card's keys, kill and PTY
    /// stream, through the control endpoint's `person_keys`, `person_kill`
    /// and `watch_terminal`). Keys and kill act only on a command with a
    /// person: on the agent's command they are refused `not_with_person` and
    /// nothing reaches it. A watch paints the screen and then follows the
    /// output the person's keys produce, and ends when the command's
    /// terminal closes; the person's kill closes the item as `terminated`.
    /// Real processes on real pseudo-terminals.
    #[test]
    fn person_operations_need_a_command_with_a_person() {
        use crate::control::{ControlAnswer, ControlOp};
        use crate::handover::HandoverRefusal;
        use crate::keys::PersonKeys;

        let mut log = TestLog::new("person_operations_need_a_command_with_a_person");
        let mut tree = ProcessTree::new("bgproc_person_operations");
        let (mut manager, transitions) = observed_manager(Duration::from_secs(300));
        let refusal = |answer: &ControlAnswer| match answer {
            ControlAnswer::HandoverRefused { refusal, .. } => Some(*refusal),
            _ => None,
        };
        let keys = |text: &str| PersonKeys::new(text.as_bytes().to_vec());

        // An id the session does not have.
        let answer = manager.answer_control(
            "ses_person",
            ControlOp::PersonKeys {
                id: "cmd-nope".to_string(),
                keys: keys("x\r"),
            },
        );
        assert_eq!(
            refusal(&answer),
            Some(HandoverRefusal::Unknown),
            "{answer:?} {log}"
        );
        let watched = manager
            .watch_control("cmd-nope")
            .map(|watch| watch.id)
            .map_err(|answer| *answer);
        assert!(
            matches!(
                watched,
                Err(ControlAnswer::HandoverRefused {
                    refusal: HandoverRefusal::Unknown,
                    ..
                })
            ),
            "{watched:?} {log}"
        );

        // The agent's command: the person's keys and kill are refused, and
        // nothing reaches it.
        let (agent_pid, agent_terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        manager
            .take_over_as(
                agent_pid,
                "read".to_string(),
                "cmd-agents",
                Some(agent_terminal),
            )
            .expect("take over");
        for op in [
            ControlOp::PersonKeys {
                id: "cmd-agents".to_string(),
                keys: keys("not-for-the-agent\r"),
            },
            ControlOp::PersonKill {
                id: "cmd-agents".to_string(),
            },
        ] {
            let answer = manager.answer_control("ses_person", op);
            assert_eq!(
                refusal(&answer),
                Some(HandoverRefusal::NotWithPerson),
                "{answer:?} {log}"
            );
        }
        std::thread::sleep(Duration::from_millis(300));
        let agents_screen = manager.answer_control(
            "ses_person",
            ControlOp::PtySnapshot {
                id: "cmd-agents".to_string(),
                max_lines: 10,
            },
        );
        let ControlAnswer::Snapshot { lines, .. } = &agents_screen else {
            panic!("the agent's command still has its screen: {agents_screen:?} {log}");
        };
        assert!(
            lines.iter().any(|line| line.contains("Password:"))
                && !lines
                    .iter()
                    .any(|line| line.contains("not-for-the-agent") || line.contains("GOT:")),
            "refused keys never reach the agent's command: {lines:?} {log}"
        );
        assert!(
            !terminated(agent_pid),
            "a refused kill kills nothing: {log}"
        );

        // A command with a person: watched, then typed into.
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        manager
            .take_over_as(pid, "sudo true".to_string(), "cmd-person", Some(terminal))
            .expect("take over");
        manager.ask_user("cmd-person", "ses_person", None).expect("hand over");
        let watch = manager.watch_control("cmd-person").expect("watch the command");
        assert_eq!(watch.id, "cmd-person", "{log}");
        let painted = String::from_utf8_lossy(&watch.screen.screen).into_owned();
        assert!(
            painted.contains("Password:"),
            "the watch paints the screen: {painted:?} {log}"
        );
        let answer = manager.answer_control(
            "ses_person",
            ControlOp::PersonKeys {
                id: "cmd-person".to_string(),
                keys: keys("sesame\r"),
            },
        );
        assert!(
            matches!(&answer, ControlAnswer::KeysSent { id, bytes: 7 } if id == "cmd-person"),
            "{answer:?} {log}"
        );
        // The output follows the screen, and the watch ends with the
        // terminal (the command exits once answered).
        let mut followed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut closed = false;
        while Instant::now() < deadline {
            match watch.screen.output.recv_timeout(Duration::from_millis(100)) {
                Ok(chunk) => followed.extend(chunk),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }
        let followed = String::from_utf8_lossy(&followed).into_owned();
        assert!(
            followed.contains("GOT:sesame"),
            "the watch follows the output: {followed:?} {log}"
        );
        assert!(
            closed && !watch.screen.lagged(),
            "the watch ends with the terminal: {log}"
        );
        assert!(
            manager.watch_control("cmd-person").is_err(),
            "a closed terminal is not watched: {log}"
        );

        // Another command with a person, killed by the person.
        let (kill_pid, kill_terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        manager
            .take_over_as(
                kill_pid,
                "passwd".to_string(),
                "cmd-kill",
                Some(kill_terminal),
            )
            .expect("take over");
        let item = manager.ask_user("cmd-kill", "ses_person", None).expect("hand over");
        let answer = manager.answer_control(
            "ses_person",
            ControlOp::PersonKill {
                id: "cmd-kill".to_string(),
            },
        );
        assert!(
            matches!(&answer, ControlAnswer::Killed { id, survivors } if id == "cmd-kill" && survivors.is_empty()),
            "{answer:?} {log}"
        );
        assert!(
            poll_until(Instant::now() + Duration::from_secs(5), || terminated(
                kill_pid
            )),
            "{log}"
        );
        let ended: Vec<HandoverTransition> = transitions
            .try_iter()
            .filter(|transition| {
                matches!(transition, HandoverTransition::Ended { item: ended, .. } if *ended == item)
            })
            .collect();
        assert!(
            matches!(
                ended.as_slice(),
                [HandoverTransition::Ended {
                    terminated: true,
                    ..
                }]
            ),
            "the person's kill closes the item as terminated: {ended:?} {log}"
        );
        manager.terminate_all();
    }

    /// The real manager behind a real control endpoint, as the recorder
    /// serves it: one-line operations through
    /// [`BackgroundProcessManager::answer_control`], watches through
    /// [`BackgroundProcessManager::watch_control`].
    struct ManagedControl(std::sync::Mutex<BackgroundProcessManager>);

    impl ManagedControl {
        fn manager(&self) -> std::sync::MutexGuard<'_, BackgroundProcessManager> {
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }

    impl crate::control::BackgroundControl for ManagedControl {
        fn answer(&self, op: crate::control::ControlOp) -> crate::control::ControlAnswer {
            self.manager().answer_control("ses_watches", op)
        }

        fn watch(
            &self,
            id: String,
        ) -> Result<crate::control::TerminalWatch, Box<crate::control::ControlAnswer>> {
            self.manager().watch_control(&id)
        }
    }

    /// Open a watch of `id` over the endpoint at `socket` and require that it
    /// began: its first line (`watching`, with the screen) arrived and shows
    /// the command's prompt. Returns the rest of the watch.
    fn open_watch(
        socket: &std::path::Path,
        id: &str,
        n: usize,
        log: &TestLog,
    ) -> crate::control::WatchFrames {
        match crate::control::watch(socket, id) {
            Ok(crate::control::WatchOutcome::Watching { screen, frames, .. }) => {
                let painted = String::from_utf8_lossy(&screen).into_owned();
                assert!(
                    painted.contains("Password:"),
                    "watch {n} got its first frame, the screen: {painted:?} {log}"
                );
                frames
            }
            other => panic!("watch {n} did not begin: {other:?} {log}"),
        }
    }

    /// ICH1 D6 follow-up: watching a terminal never takes the capacity the
    /// person's own keys need. With [`crate::control::MAX_CONNECTIONS`] watches
    /// open on a live command — each one proved open and receiving: its first
    /// frame, the screen, arrived — the endpoint still answers one-line
    /// requests, and the person's keys reach the command: every watch then
    /// follows the output they produce. Real manager, real control socket,
    /// real process on a real pseudo-terminal; no mocks.
    ///
    /// Before the fix a watch held one of the endpoint's
    /// [`crate::control::MAX_CONNECTIONS`] connections for as long as it
    /// lasted, so these watches made every later request fail at the door.
    #[test]
    fn open_terminal_watches_leave_the_person_their_keys() {
        use crate::control::{
            ControlAnswer, ControlEndpoint, ControlOp, MAX_CONNECTIONS, MAX_TERMINAL_WATCHES,
            WatchFrame,
        };
        use crate::keys::PersonKeys;
        use std::sync::Arc;

        let mut log = TestLog::new("open_terminal_watches_leave_the_person_their_keys");
        let mut tree = ProcessTree::new("bgproc_watches_keys");
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        let mut manager = BackgroundProcessManager::default();
        manager
            .take_over_as(pid, "sudo true".to_string(), "cmd-watched", Some(terminal))
            .expect("take over");
        manager.ask_user("cmd-watched", "ses_watches", None).expect("hand over");
        let handler = Arc::new(ManagedControl(std::sync::Mutex::new(manager)));
        let dir = tempfile::tempdir().expect("scratch");
        let endpoint =
            ControlEndpoint::bind_in(dir.path(), "ses_watches", handler.clone()).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();

        // As many watches as the endpoint has one-line slots: before the
        // fix, exactly enough to fill them.
        const { assert!(MAX_CONNECTIONS <= MAX_TERMINAL_WATCHES) };
        let mut watches: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|n| open_watch(&socket, "cmd-watched", n, &log))
            .collect();
        log.line(format!("{} watches open", watches.len()));

        // One-line requests are still answered while every watch is open.
        let listed = crate::control::request(&socket, ControlOp::ListBackground {});
        log.line(format!("list_background: {listed:?}"));
        assert!(
            matches!(&listed, Ok(ControlAnswer::Background { processes, .. }) if processes.len() == 1),
            "list_background is answered with {MAX_CONNECTIONS} watches open: {listed:?} {log}"
        );
        let typed = crate::control::request(
            &socket,
            ControlOp::PersonKeys {
                id: "cmd-watched".to_string(),
                keys: PersonKeys::new(b"sesame\r".to_vec()),
            },
        );
        log.line(format!("person_keys: {typed:?}"));
        assert!(
            matches!(&typed, Ok(ControlAnswer::KeysSent { id, bytes: 7 }) if id == "cmd-watched"),
            "the person's keys are answered with {MAX_CONNECTIONS} watches open: {typed:?} {log}"
        );

        // The keys reached the command: every watch follows its answer, and
        // ends with its terminal.
        for (n, frames) in watches.iter_mut().enumerate() {
            let mut followed = Vec::new();
            let mut ended = false;
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                match frames.next_frame() {
                    Some(Ok(WatchFrame::Output { data })) => {
                        use base64::Engine as _;
                        followed.extend(
                            base64::engine::general_purpose::STANDARD
                                .decode(data.as_bytes())
                                .expect("base64 output"),
                        );
                    }
                    Some(Ok(WatchFrame::KeepAlive {})) => {}
                    Some(Ok(WatchFrame::Ended {})) => {
                        ended = true;
                        break;
                    }
                    other => panic!("watch {n} broke off: {other:?} {log}"),
                }
            }
            let followed = String::from_utf8_lossy(&followed).into_owned();
            assert!(
                followed.contains("GOT:sesame"),
                "watch {n} follows the person's keys: {followed:?} {log}"
            );
            assert!(ended, "watch {n} ends with the terminal: {log}");
        }
        drop(endpoint);
        let _ = handler.manager().terminate_all();
    }

    /// ICH1 D6 follow-up: a watch past
    /// [`crate::control::MAX_TERMINAL_WATCHES`] is refused at once with
    /// `too_many_watchers`, and a watch that ends gives its slot back —
    /// exactly one each: after all of them close (and after every refusal on
    /// the way), the full number opens again and the next is refused again,
    /// so no path leaks a slot or frees one twice. Real manager, real control
    /// socket, real process on a real pseudo-terminal; no mocks.
    #[test]
    fn a_watch_past_the_watch_limit_is_refused_and_a_closed_watch_frees_its_slot() {
        use crate::control::{ControlAnswer, ControlEndpoint, MAX_TERMINAL_WATCHES, WatchOutcome};
        use std::sync::Arc;

        let mut log = TestLog::new(
            "a_watch_past_the_watch_limit_is_refused_and_a_closed_watch_frees_its_slot",
        );
        let mut tree = ProcessTree::new("bgproc_watch_limit");
        let (pid, terminal) = spawn_prompt_on_pty(&mut tree, &mut log);
        let mut manager = BackgroundProcessManager::default();
        manager
            .take_over_as(pid, "read".to_string(), "cmd-limit", Some(terminal))
            .expect("take over");
        let handler = Arc::new(ManagedControl(std::sync::Mutex::new(manager)));
        let dir = tempfile::tempdir().expect("scratch");
        let endpoint =
            ControlEndpoint::bind_in(dir.path(), "ses_watches", handler.clone()).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();

        // The watch over the limit: refused, at once, with the limit.
        let over_the_limit = |label: &str, log: &TestLog| {
            let asked = Instant::now();
            let outcome = crate::control::watch(&socket, "cmd-limit");
            let took = asked.elapsed();
            match outcome {
                Ok(WatchOutcome::Refused(ControlAnswer::TooManyWatchers { limit, message })) => {
                    assert_eq!(limit, MAX_TERMINAL_WATCHES, "{label}: {log}");
                    assert!(!message.is_empty(), "{label}: {log}");
                }
                other => panic!("{label}: refused as too_many_watchers, got {other:?} {log}"),
            }
            assert!(
                took < Duration::from_secs(2),
                "{label}: refused at once, not after {took:?}: {log}"
            );
        };

        let watches: Vec<_> = (0..MAX_TERMINAL_WATCHES)
            .map(|n| open_watch(&socket, "cmd-limit", n, &log))
            .collect();
        over_the_limit("one past the limit", &log);
        over_the_limit("and again", &log);

        // Close every watch: each slot comes back once the recorder notices
        // (its next keep-alive write fails), and the refusals above took none.
        drop(watches);
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut reopened = Vec::new();
        while reopened.len() < MAX_TERMINAL_WATCHES && Instant::now() < deadline {
            match crate::control::watch(&socket, "cmd-limit") {
                Ok(WatchOutcome::Watching { frames, .. }) => reopened.push(frames),
                Ok(WatchOutcome::Refused(ControlAnswer::TooManyWatchers { .. })) => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                other => panic!("reopening a watch: {other:?} {log}"),
            }
        }
        log.line(format!("{} watches reopened", reopened.len()));
        assert_eq!(
            reopened.len(),
            MAX_TERMINAL_WATCHES,
            "every closed watch gave its slot back: {log}"
        );
        over_the_limit("past the limit again, after the slots came back", &log);
        drop(reopened);
        drop(endpoint);
        let _ = handler.manager().terminate_all();
    }
}
