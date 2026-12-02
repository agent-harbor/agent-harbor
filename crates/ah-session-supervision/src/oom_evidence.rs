// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authoritative OOM evidence read from a Linux cgroup v2 `memory.events`
//! file (Agent Session Supervision §5: "Kernel, cgroup, Job Object, or
//! provider evidence proves OOM").
//!
//! The file's format and counters are the kernel's
//! (<https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files>):
//! one `<key> <count>` pair per line, where `oom_kill` counts the processes
//! of the cgroup's subtree the OOM killer killed and `oom_group_kill` the
//! times it killed the whole group. The counters only grow, so a session
//! reads them when its execution starts ([`CgroupOomWatch::capture`]) and
//! again when it ends ([`CgroupOomWatch::evidence`]); the pair is recorded as
//! an [`OomEvidenceSource::CgroupMemoryEvents`], which
//! [`ah_domain_types::session_supervision::classify_termination`] attributes
//! to the execution only when it proves the execution was killed. Nothing
//! here infers an OOM from an exit status or a signal.
//!
//! Which cgroup a session's execution runs in is for whoever contains the
//! execution to record. On Linux that is the session cgroup the containment
//! controller creates (`ah_proc_contain::linux::SessionContainer`), and
//! [`crate::session_oom`] takes this module's baseline there at launch and
//! reads it again when the execution ends or is lost (milestone M4). This
//! module reads whatever cgroup directory it is given.
//! A process's cgroup v2 directory is found from `/proc/<pid>/cgroup` by
//! `ah_proc_contain::linux::process_cgroup_dir`, which this crate already
//! depends on (Linux); this module does not parse that file again.
//!
//! # Why `memory.events` is parsed here and not by `sandbox-cgroups`
//!
//! `sandbox-cgroups` also reads `memory.events`, but its parser is not
//! reusable for evidence:
//!
//! - It is private (`read_keyed_u64_file`). Its only public route is
//!   `CgroupManager::collect_metrics`, which reads the file of the cgroup
//!   that one manager created, and only when it was configured with a memory
//!   limit. Evidence must be read from whichever cgroup an execution ran in
//!   (a sandbox's, an `ah-proc-contain` containment cgroup, a systemd scope),
//!   limited or not, given only its directory.
//! - It accepts any keys and requires none. Read through it, a file that is
//!   not a memory controller's would yield no `oom_kill` counter, which a
//!   caller would have to treat as zero: an "unchanged counters" reading
//!   that is not evidence of anything. [`parse_memory_events`] refuses such
//!   a file, because an OOM claim, and its absence, rest on these counters.
//! - The whole crate is `#![cfg(target_os = "linux")]`, while this parser is
//!   plain text parsing that the M3 tests run on every Unix host.
//!
//! Exporting that helper would still leave the key checks, the error type
//! and the platform gate to do here, so it would remove almost no code. The
//! reverse dependency (`sandbox-cgroups` on this crate) would pull the
//! supervision crate's database dependencies into the sandbox helper.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use ah_domain_types::session_supervision::OomEvidenceSource;
use serde::{Deserialize, Serialize};

/// The file a cgroup v2 memory controller reports its events in.
pub const MEMORY_EVENTS_FILE: &str = "memory.events";

/// The counters of a `memory.events` file this module reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CgroupMemoryEvents {
    /// Times the cgroup's memory usage reached `memory.max` and the OOM
    /// killer was about to run. Not itself a kill.
    pub oom: u64,
    pub oom_kill: u64,
    /// Absent before Linux 5.17; read as zero then.
    pub oom_group_kill: u64,
}

/// A `memory.events` file that cannot be read as the kernel writes it.
#[derive(Debug)]
pub enum MemoryEventsError {
    Io { path: PathBuf, source: io::Error },
    Malformed { line: String },
    MissingKey(&'static str),
}

impl fmt::Display for MemoryEventsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Self::Malformed { line } => write!(f, "malformed memory.events line {line:?}"),
            Self::MissingKey(key) => write!(f, "memory.events has no `{key}` counter"),
        }
    }
}

impl std::error::Error for MemoryEventsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Parse the text of a `memory.events` file. Unknown keys (`low`, `high`,
/// `max`, and any the kernel adds later) are skipped; `oom` and `oom_kill`
/// are required, because a file without them is not a memory controller's.
pub fn parse_memory_events(text: &str) -> Result<CgroupMemoryEvents, MemoryEventsError> {
    let mut oom = None;
    let mut oom_kill = None;
    let mut oom_group_kill = None;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let malformed = || MemoryEventsError::Malformed {
            line: line.to_string(),
        };
        let mut fields = line.split_whitespace();
        let (Some(key), Some(value), None) = (fields.next(), fields.next(), fields.next()) else {
            return Err(malformed());
        };
        let value: u64 = value.parse().map_err(|_| malformed())?;
        match key {
            "oom" => oom = Some(value),
            "oom_kill" => oom_kill = Some(value),
            "oom_group_kill" => oom_group_kill = Some(value),
            _ => {}
        }
    }
    Ok(CgroupMemoryEvents {
        oom: oom.ok_or(MemoryEventsError::MissingKey("oom"))?,
        oom_kill: oom_kill.ok_or(MemoryEventsError::MissingKey("oom_kill"))?,
        oom_group_kill: oom_group_kill.unwrap_or(0),
    })
}

/// Read `<cgroup_dir>/memory.events`.
pub fn read_memory_events(cgroup_dir: &Path) -> Result<CgroupMemoryEvents, MemoryEventsError> {
    let path = cgroup_dir.join(MEMORY_EVENTS_FILE);
    let text = std::fs::read_to_string(&path).map_err(|source| MemoryEventsError::Io {
        path: path.clone(),
        source,
    })?;
    parse_memory_events(&text)
}

/// The `memory.events` counters of one cgroup when an execution started.
///
/// Serializable so that a supervisor that loses its memory (a daemon restart)
/// can read the counters again against the baseline it recorded at launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgroupOomWatch {
    cgroup_dir: PathBuf,
    baseline: CgroupMemoryEvents,
}

impl CgroupOomWatch {
    /// Read the baseline counters of `cgroup_dir`.
    pub fn capture(cgroup_dir: impl Into<PathBuf>) -> Result<Self, MemoryEventsError> {
        let cgroup_dir = cgroup_dir.into();
        let baseline = read_memory_events(&cgroup_dir)?;
        Ok(Self {
            cgroup_dir,
            baseline,
        })
    }

    /// A watch whose baseline was recorded earlier (for an execution that
    /// was lost and is examined again).
    pub fn from_baseline(cgroup_dir: impl Into<PathBuf>, baseline: CgroupMemoryEvents) -> Self {
        Self {
            cgroup_dir: cgroup_dir.into(),
            baseline,
        }
    }

    pub fn cgroup_dir(&self) -> &Path {
        &self.cgroup_dir
    }

    pub fn baseline(&self) -> CgroupMemoryEvents {
        self.baseline
    }

    /// Read the counters again and record both readings as evidence. The
    /// evidence is recorded whether or not a counter moved: whether it
    /// proves an OOM kill of the execution is
    /// [`OomEvidenceSource::attributes`]' decision, made with the observed
    /// termination.
    pub fn evidence(&self) -> Result<OomEvidenceSource, MemoryEventsError> {
        let after = read_memory_events(&self.cgroup_dir)?;
        Ok(self.evidence_from(after))
    }

    /// The evidence of a reading already taken: the baseline and `after`,
    /// both recorded, so that attribution compares the two and never reads
    /// an absolute counter.
    pub fn evidence_from(&self, after: CgroupMemoryEvents) -> OomEvidenceSource {
        OomEvidenceSource::CgroupMemoryEvents {
            cgroup: self.cgroup_dir.display().to_string(),
            oom_kill_before: self.baseline.oom_kill,
            oom_kill_after: after.oom_kill,
            oom_group_kill_before: self.baseline.oom_group_kill,
            oom_group_kill_after: after.oom_group_kill,
        }
    }
}
