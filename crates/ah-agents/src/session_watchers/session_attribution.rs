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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_core::observed_events::AgentType;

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
    /// The map names the recorded agent or a process it started.
    Child,
    /// The map names another live process: it is that process's session,
    /// never this recording's.
    Another,
    /// The map names no process.
    Unmapped,
}

/// The most registry entries read from one store on one pass. A real
/// registry holds one entry per running Claude Code; the bound keeps an
/// agent-controlled directory from stalling discovery.
const REGISTRY_ENTRY_LIMIT: usize = 4096;

/// How often a session file nobody holds open is looked for among the open
/// descriptors again: the scan walks every process's descriptors.
const DESCRIPTOR_RESCAN_INTERVAL: Duration = Duration::from_secs(1);

/// The verdicts of one recording's discovery, kept from pass to pass.
///
/// A verdict once learnt is kept: a session named for a process of the
/// recorded agent stays the child's after that process exits (a short run
/// removes its registry entry when it ends, possibly before the transcript is
/// first seen), and one named for another process stays another's. A
/// session named for both is another's: a session another process also runs
/// is not this recording's alone, so it is never forwarded.
#[derive(Debug)]
pub(crate) struct SessionAttributor {
    map: Option<NativeSessionProcessMap>,
    agent_pid: Option<u32>,
    /// Registry verdicts, by native session id.
    sessions: HashMap<String, SessionAttribution>,
    /// Descriptor verdicts, by session file; an unmapped file with the time
    /// it was last looked for.
    files: HashMap<PathBuf, (SessionAttribution, Option<Instant>)>,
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

    /// Whether the agent's store declares a session map at all.
    pub(crate) fn has_map(&self) -> bool {
        self.map.is_some()
    }

    /// Read what the stores under the watch `roots` say now: every pass, from
    /// launch on, so that a registry entry that lives only while its short
    /// run does is seen.
    pub(crate) fn observe(&mut self, roots: &[PathBuf]) {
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
            for (pid, session_id) in crate::native_session_owner::ClaudeRegistration::live_entries(
                config_dir,
                REGISTRY_ENTRY_LIMIT,
            ) {
                let verdict = if descends_from(pid, agent_pid) {
                    SessionAttribution::Child
                } else {
                    SessionAttribution::Another
                };
                learn(self.sessions.entry(session_id).or_insert(verdict), verdict);
            }
        }
    }

    /// The verdict on the session `session_id` in `session_file`.
    pub(crate) fn attribute(
        &mut self,
        session_file: &Path,
        session_id: &str,
    ) -> SessionAttribution {
        match self.map {
            None => SessionAttribution::Unmapped,
            Some(NativeSessionProcessMap::ClaudeRegistry) => {
                self.sessions.get(session_id).copied().unwrap_or(SessionAttribution::Unmapped)
            }
            Some(NativeSessionProcessMap::OpenDescriptor) => {
                self.attribute_by_descriptor(session_file)
            }
        }
    }

    fn attribute_by_descriptor(&mut self, session_file: &Path) -> SessionAttribution {
        let Some(agent_pid) = self.agent_pid else {
            return SessionAttribution::Unmapped;
        };
        let now = Instant::now();
        if let Some((verdict, looked)) = self.files.get(session_file) {
            let fresh =
                looked.is_some_and(|at| now.duration_since(at) < DESCRIPTOR_RESCAN_INTERVAL);
            if *verdict != SessionAttribution::Unmapped || fresh {
                return *verdict;
            }
        }
        // Only a holder in the agent's tree tells whose the file is. Every
        // other holder may be a recorder (each holds a candidate open while
        // it proves the file stable, this one included) or a tool, so it
        // proves nothing: without the child's holder the file is unmapped.
        let verdict = if crate::native_session_owner::open_descriptor_holders(session_file)
            .into_iter()
            .any(|pid| descends_from(pid, agent_pid))
        {
            SessionAttribution::Child
        } else {
            SessionAttribution::Unmapped
        };
        let looked = (verdict == SessionAttribution::Unmapped).then_some(now);
        self.files.insert(session_file.to_path_buf(), (verdict, looked));
        verdict
    }
}

/// Fold the verdict `seen` into `known`: another process's wins, since a
/// session another process runs too is not this recording's alone.
fn learn(known: &mut SessionAttribution, seen: SessionAttribution) {
    *known = match (*known, seen) {
        (SessionAttribution::Another, _) | (_, SessionAttribution::Another) => {
            SessionAttribution::Another
        }
        (SessionAttribution::Child, _) | (_, SessionAttribution::Child) => {
            SessionAttribution::Child
        }
        _ => SessionAttribution::Unmapped,
    };
}

/// Whether `pid` is `ancestor` or a process it started, through at most 64
/// generations of parents.
pub(crate) fn descends_from(pid: u32, ancestor: u32) -> bool {
    #[cfg(unix)]
    {
        let mut current = pid;
        for _ in 0..64 {
            if current == ancestor {
                return true;
            }
            match ah_command_relay::server::parent_of(current) {
                Some(parent) if parent != current && parent != 0 => current = parent,
                _ => return false,
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        pid == ancestor
    }
}
