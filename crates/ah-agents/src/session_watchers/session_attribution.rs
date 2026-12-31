// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which process runs a native session: the session map each agent's native
//! store declares, and the verdict the recorder's discovery takes from it
//! (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant",
//! rule 3; operator decision, 2026-11-12).
//!
//! A shared native home holds the sessions of every live agent of a
//! workspace: two host-home launches, or the concurrent reviewers of
//! `ah implement --loop rigid`, write their transcripts side by side, and the
//! launch rules (workspace, creation time, pre-spawn baseline) accept every
//! one of them. Asking which process runs each session lets every recording
//! follow its own child's sessions and no other, so no recording is left
//! without its transcript and none is followed twice. The question is asked
//! of the agent's own store, in the way the agent declares
//! ([`native_session_process_map`]), never through one agent's hooks, and an
//! agent whose store answers nothing gets no verdict but
//! [`SessionAttribution::Unmapped`].
//!
//! A recording can run inside another's agent (an agent that runs `ah review`
//! or `ah agent record` itself), so the inner recording's agent descends from
//! the outer one's. A session belongs to the nearest recording: the outer
//! recording takes a session as its child's only when the path from the
//! session's process up to its own agent passes through no other live
//! recording's agent ([`OtherRecordings`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::observed_events::AgentType;
use serde::Serialize;

/// The name of the AHR observation that records one attribution decision
/// (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant",
/// rule 3, "Each attribution decision is recorded in the AHR"; operator
/// decision, 2026-11-13). It is written to the recording only.
pub const NATIVE_ATTRIBUTION_EVENT: &str = "session.native.attribution";

/// Why a recording followed a native main session, or left it out: the
/// `reason` of a [`NATIVE_ATTRIBUTION_EVENT`] (rule 3's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttributionReason {
    /// The session map names this recording's agent, or a process it
    /// started, and this recording is the tuple's first (the session a
    /// Claude Code agent goes on in after `/clear` included).
    Own,
    /// The map names this recording's agent, and this recording joined the
    /// tuple as a companion.
    Joined,
    /// No map names a process, and this recording is the tuple's first and
    /// alone on it since its launch.
    UnmappedAlone,
    /// The session the launch names or continues (rule 4), followed as
    /// rule 3 allows.
    Resumed,
    /// The map names another process, or a process of another recording's
    /// agent nested in this one's.
    Another,
    /// No map names a process, and this recording may not follow an unmapped
    /// session; also a recording that runs without native ingestion because
    /// its agent declares no map and another recording holds its tuple.
    Unknown,
}

impl AttributionReason {
    /// Whether a session with this verdict is followed.
    #[must_use]
    pub fn followed(self) -> bool {
        matches!(
            self,
            Self::Own | Self::Joined | Self::UnmappedAlone | Self::Resumed
        )
    }
}

/// One attribution decision, as the AHR records it (the payload of
/// [`NATIVE_ATTRIBUTION_EVENT`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttributionRecord {
    /// The native session's id; `None` for a recording without native
    /// ingestion.
    pub native_session_id: Option<String>,
    /// The session's main transcript, lossily as UTF-8 so that every path
    /// serializes; `None` as above.
    pub transcript: Option<String>,
    /// Whether the recording follows the session.
    pub followed: bool,
    pub reason: AttributionReason,
}

impl AttributionRecord {
    /// The decision `reason` on the session `native_session_id`, whose main
    /// transcript is `transcript`.
    #[must_use]
    pub fn new(native_session_id: &str, transcript: &Path, reason: AttributionReason) -> Self {
        Self {
            native_session_id: Some(native_session_id.to_owned()),
            transcript: Some(transcript.to_string_lossy().into_owned()),
            followed: reason.followed(),
            reason,
        }
    }

    /// The one decision of a recording that runs without native ingestion
    /// because its agent declares no session map and another recording
    /// holds its tuple: no session, not followed, `unknown`.
    #[must_use]
    pub fn without_native_ingestion() -> Self {
        Self {
            native_session_id: None,
            transcript: None,
            followed: false,
            reason: AttributionReason::Unknown,
        }
    }

    /// The observation's payload, as JSON. Every field is a string, a
    /// bool or null, so it always serializes.
    #[must_use]
    pub fn payload(&self) -> String {
        serde_json::json!({
            "native_session_id": self.native_session_id,
            "transcript": self.transcript,
            "followed": self.followed,
            "reason": self.reason,
        })
        .to_string()
    }
}

/// The attribution decisions a recording's discovery has taken and the
/// recorder has not yet written, shared between the watcher, which appends
/// them, and the recorder, which drains them into its AHR
/// (`NativeSessionWatchPlan::attribution_log`).
#[derive(Debug, Clone, Default)]
pub struct AttributionLog(Arc<Mutex<Vec<AttributionRecord>>>);

impl AttributionLog {
    pub(crate) fn push(&self, record: AttributionRecord) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(record);
    }

    /// The decisions taken since the last call, oldest first.
    #[must_use]
    pub fn drain(&self) -> Vec<AttributionRecord> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// How an agent's native store maps a session to the process that runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSessionProcessMap {
    /// Claude Code's live-session registry: a running Claude Code keeps
    /// `<config dir>/sessions/<pid>.json`, naming its pid, the session it
    /// runs and its start time, beside `<config dir>/projects`, the store's
    /// watch root ([`crate::native_session_owner::ClaudeRegistration`]).
    ClaudeRegistry,
    /// The process that holds the session file open (Linux `/proc/<pid>/fd`).
    /// Codex keeps its rollout open while it runs (observed in 0.154 and
    /// 0.162; `crate::native_session_owner`, rule 3). It names the child
    /// only: recorders hold candidates open too, so another holder is no
    /// proof that the session is another process's, and the file is then
    /// unmapped.
    OpenDescriptor,
}

/// The session map `agent`'s native store declares, or `None` when it has
/// none: its sessions are then [`SessionAttribution::Unmapped`], and a
/// recording of it can follow them only alone (rule 3).
#[must_use]
pub fn native_session_process_map(agent: &AgentType) -> Option<NativeSessionProcessMap> {
    match agent {
        AgentType::ClaudeCode => Some(NativeSessionProcessMap::ClaudeRegistry),
        AgentType::Codex if cfg!(target_os = "linux") => {
            Some(NativeSessionProcessMap::OpenDescriptor)
        }
        _ => None,
    }
}

/// Whose a launch-valid native session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionAttribution {
    /// The map names the recorded agent or a process it started, and no
    /// other recording's agent between them.
    Child,
    /// The map names another live process: it is that process's session,
    /// never this recording's.
    Another,
    /// The map names no process, or none this recording can place.
    Unmapped,
}

/// The agents of the other live recordings of this recording's tuples, as
/// their lease files name them (`NativeSessionWatchPlan::other_recordings`).
#[derive(Debug, Default)]
pub(crate) struct OtherRecordings {
    /// Their agents' pids.
    pub(crate) agents: HashSet<u32>,
    /// A live recording whose agent is not known yet (it has taken its lease
    /// and not started its agent, or its lease cannot be read): no session
    /// can be placed on this recording's side of it, so none is the child's
    /// until it is known.
    pub(crate) unknown: bool,
}

/// The most registry entries read from one store on one pass. A real
/// registry holds one entry per running Claude Code; the bound keeps an
/// agent-controlled directory from stalling discovery.
const REGISTRY_ENTRY_LIMIT: usize = 4096;

/// How often a session file no process of the agent holds open is looked for
/// among the agent's descriptors again.
const DESCRIPTOR_RESCAN_INTERVAL: Duration = Duration::from_secs(1);

/// The processes the map named for one session: each with its chain of
/// ancestors up to the recorded agent (the agent excluded) when it is one of
/// the agent's descendants, `None` when it is not.
type Named = HashMap<u32, Option<Vec<u32>>>;

/// The verdicts of one recording's discovery, kept from pass to pass.
///
/// What the map said is kept: a session named for a process of the recorded
/// agent stays named for it after that process exits (a short run removes
/// its registry entry when it ends, possibly before the transcript is first
/// seen), and one named for another process stays another's. A session
/// named for both is another's: a session another process also runs is not
/// this recording's alone, so it is never forwarded.
#[derive(Debug)]
pub(crate) struct SessionAttributor {
    map: Option<NativeSessionProcessMap>,
    agent_pid: Option<u32>,
    /// Registry findings, by native session id.
    sessions: HashMap<String, Named>,
    /// Descriptor findings, by session file, with when an unheld file was
    /// last looked for.
    files: HashMap<PathBuf, (Named, Option<Instant>)>,
}

impl SessionAttributor {
    /// The attributor of a recording whose agent's store declares `map`, and
    /// whose agent is the process `agent_pid` (none known: every session is
    /// unmapped, since none can be told to be the child's).
    pub(crate) fn new(map: Option<NativeSessionProcessMap>, agent_pid: Option<u32>) -> Self {
        Self {
            map,
            agent_pid,
            sessions: HashMap::new(),
            files: HashMap::new(),
        }
    }

    /// The agent's session map, if its store declares one.
    pub(crate) fn map(&self) -> Option<NativeSessionProcessMap> {
        self.map
    }

    /// Whether the agent's store declares a session map at all.
    pub(crate) fn has_map(&self) -> bool {
        self.map.is_some()
    }

    /// Read what the stores under the watch `roots` say now: every pass, from
    /// launch on, so that a registry entry that lives only while its short
    /// run does is seen. `registry` parses each entry file once per version
    /// of it.
    pub(crate) fn observe(
        &mut self,
        roots: &[PathBuf],
        registry: &mut crate::native_session_owner::ClaudeRegistryReader,
    ) {
        if self.map != Some(NativeSessionProcessMap::ClaudeRegistry) {
            return;
        }
        let Some(agent_pid) = self.agent_pid else {
            return;
        };
        for root in roots {
            // The watch root is `<config dir>/projects`.
            let Some(config_dir) = root.parent() else {
                continue;
            };
            for (pid, session_id) in registry.live_entries(config_dir, REGISTRY_ENTRY_LIMIT) {
                let named = self.sessions.entry(session_id).or_default();
                named.entry(pid).or_insert_with(|| ancestry(pid, agent_pid));
            }
        }
    }

    /// The verdict on the session `session_id` in `session_file`, given the
    /// agents of the other live recordings of this recording's tuples (asked
    /// only when a process of the agent is named).
    pub(crate) fn attribute(
        &mut self,
        session_file: &Path,
        session_id: &str,
        others: &mut dyn FnMut() -> OtherRecordings,
    ) -> SessionAttribution {
        let named = match self.map {
            None => return SessionAttribution::Unmapped,
            Some(NativeSessionProcessMap::ClaudeRegistry) => match self.sessions.get(session_id) {
                Some(named) => named,
                None => return SessionAttribution::Unmapped,
            },
            Some(NativeSessionProcessMap::OpenDescriptor) => self.held_by_the_agent(session_file),
        };
        verdict(named, others)
    }

    /// The processes of the agent that hold `session_file` open. Only the
    /// agent's own descendants are looked at: any other holder (a recorder
    /// pinning a candidate, a tool) proves nothing.
    fn held_by_the_agent(&mut self, session_file: &Path) -> &Named {
        let now = Instant::now();
        let stale = match self.files.get(session_file) {
            None => true,
            Some((named, looked)) => {
                named.is_empty()
                    && looked.is_none_or(|at| now.duration_since(at) >= DESCRIPTOR_RESCAN_INTERVAL)
            }
        };
        if stale {
            let mut named = Named::new();
            if let Some(agent_pid) = self.agent_pid {
                let descendants = descendants_of(agent_pid);
                for pid in crate::native_session_owner::open_descriptor_holders_among(
                    session_file,
                    &descendants,
                ) {
                    named.insert(pid, ancestry(pid, agent_pid));
                }
            }
            let looked = named.is_empty().then_some(now);
            self.files.insert(session_file.to_path_buf(), (named, looked));
        }
        &self.files[session_file].0
    }
}

/// The verdict on a session whose map named the processes in `named`.
fn verdict(named: &Named, others: &mut dyn FnMut() -> OtherRecordings) -> SessionAttribution {
    if named.is_empty() {
        return SessionAttribution::Unmapped;
    }
    if named.values().any(Option::is_none) {
        return if cfg!(unix) {
            SessionAttribution::Another
        } else {
            // Off Unix only the agent's own pid is known, not its
            // descendants (an npm launcher's `node` is one), so a process
            // that is not the agent cannot be placed: no verdict.
            SessionAttribution::Unmapped
        };
    }
    // Each named process descends from the agent: the session is the child's
    // unless another live recording's agent lies between them (a recording
    // run inside this one's agent).
    let others = others();
    if others.unknown {
        return SessionAttribution::Unmapped;
    }
    let nested = named
        .values()
        .flatten()
        .any(|chain| chain.iter().any(|pid| others.agents.contains(pid)));
    if nested {
        SessionAttribution::Another
    } else {
        SessionAttribution::Child
    }
}

/// The chain from `pid` up to `ancestor` (`pid` included, `ancestor` not),
/// when `pid` is `ancestor` or a process it started, through at most 64
/// generations of parents; `None` when it is not.
pub(crate) fn ancestry(pid: u32, ancestor: u32) -> Option<Vec<u32>> {
    #[cfg(unix)]
    {
        let mut chain = Vec::new();
        let mut current = pid;
        for _ in 0..64 {
            if current == ancestor {
                return Some(chain);
            }
            chain.push(current);
            match ah_command_relay::server::parent_of(current) {
                Some(parent) if parent != current && parent != 0 => current = parent,
                _ => return None,
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        (pid == ancestor).then(Vec::new)
    }
}

/// Whether `pid` is `ancestor` or a process it started.
pub(crate) fn descends_from(pid: u32, ancestor: u32) -> bool {
    ancestry(pid, ancestor).is_some()
}

/// `ancestor` and every process it started that this user may inspect, from
/// one pass over `/proc` (Linux; elsewhere `ancestor` alone).
fn descendants_of(ancestor: u32) -> HashSet<u32> {
    // Only the Linux walk adds to it.
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut found = HashSet::from([ancestor]);
    #[cfg(target_os = "linux")]
    {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let Ok(processes) = std::fs::read_dir("/proc") else {
            return found;
        };
        for process in processes.map_while(Result::ok) {
            let Some(pid) = process.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(parent) = ah_command_relay::server::parent_of(pid) {
                children.entry(parent).or_default().push(pid);
            }
        }
        let mut pending = vec![ancestor];
        while let Some(parent) = pending.pop() {
            for &child in children.get(&parent).into_iter().flatten() {
                if found.insert(child) {
                    pending.push(child);
                }
            }
        }
    }
    found
}
