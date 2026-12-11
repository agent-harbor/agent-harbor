// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The platform half of the engine.
//!
//! [`HangDiagnosticEngine`](super::HangDiagnosticEngine) owns the ladder —
//! the order of the levels, their budgets, early stopping, focus selection,
//! progress scoring, runtime probes and bundle assembly — and is the same on
//! every platform. What a level *looks at* is platform-specific: Linux reads
//! `/proc` syscalls and wait channels, macOS reads libproc thread states and
//! samples stacks with `sample(1)`. A [`DiagnosticBackend`] supplies that,
//! through a [`LevelSession`] per diagnosis so a later level can build on an
//! earlier one's observations (macOS L1 compares against L0's snapshot).

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ah_proc_inspect::ProcessInspector;

use crate::budget::DiagnosticBudget;
use crate::category::BlockedCategory;
use crate::classification::Classification;
use crate::error::DiagError;
use crate::evidence::StackEvidence;
use crate::network::{NetworkDiagnostics, TcpState};
use crate::progress::ProgressSampler;

/// How L2 should sample stacks.
#[derive(Debug, Clone, Copy)]
pub struct StackPlan {
    /// Samples per thread.
    pub samples: usize,
    /// Time between samples.
    pub interval: Duration,
    /// Stack samples required before a stable stack (the same code path in
    /// every sample) is read as one ([`super::EngineConfig::stable_stack_samples`]).
    pub stable_samples: usize,
}

/// What one level found.
#[derive(Debug, Clone, Default)]
pub struct LevelFindings {
    /// The classification the level supports, or `None` when it saw nothing
    /// that changes the picture.
    pub classification: Option<Classification>,
    /// Why this level's evidence is degraded, if it is.
    pub degraded: Vec<String>,
    /// Stack evidence (L2).
    pub stacks: Option<StackEvidence>,
    /// Socket evidence (L3).
    pub network: Option<NetworkDiagnostics>,
    /// Whether the level saw the process actively executing (varying stacks
    /// at high CPU, CPU with system calls) — i.e. not stalled.
    pub active: bool,
}

impl LevelFindings {
    /// Findings carrying only a classification.
    pub fn classified(classification: Classification) -> Self {
        Self {
            classification: Some(classification),
            ..Self::default()
        }
    }

    /// Findings that only say the level could not run.
    pub fn degraded(reason: impl Into<String>) -> Self {
        Self {
            degraded: vec![reason.into()],
            ..Self::default()
        }
    }
}

/// One diagnosis's platform state. Created by
/// [`DiagnosticBackend::session`], used for one diagnosis, then dropped.
pub trait LevelSession: Send {
    /// L0 (≤ 200 ms): classify `pid` quickly. Called for each process of the
    /// tree the engine considers.
    ///
    /// # Errors
    ///
    /// [`DiagError::ProcessNotFound`] when `pid` is gone; other errors when
    /// it cannot be inspected at all.
    fn level0(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError>;

    /// L1 (≤ 1 s): per-thread wait analysis of the focus process.
    ///
    /// # Errors
    ///
    /// As [`Self::level0`].
    fn level1(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError>;

    /// L2 (≤ 3 s): stack sampling of the focus process.
    ///
    /// # Errors
    ///
    /// As [`Self::level0`]; an unavailable sampler is a degraded
    /// [`LevelFindings`], not an error.
    fn level2(
        &mut self,
        pid: u32,
        plan: &StackPlan,
        budget: &DiagnosticBudget,
        cancel: &AtomicBool,
    ) -> Result<LevelFindings, DiagError>;

    /// L3 (≤ 10 s): socket inspection of the focus process.
    ///
    /// # Errors
    ///
    /// As [`Self::level0`].
    fn level3(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError>;
}

/// A platform's diagnostic primitives. See the module documentation.
pub trait DiagnosticBackend: Send + Sync {
    /// The platform label recorded in bundles (`linux`, `macos`, `mock`).
    fn platform(&self) -> &'static str;

    /// Process tree, thread and descriptor inspection.
    fn inspector(&self) -> &dyn ProcessInspector;

    /// Per-process cumulative progress counters.
    fn progress_sampler(&self) -> &dyn ProgressSampler;

    /// A fresh per-diagnosis session.
    fn session(&self) -> Box<dyn LevelSession>;

    /// Limitations that degrade every diagnosis on this platform (macOS: no
    /// `task_for_pid`). Recorded in every bundle's degradation reasons.
    fn standing_limitations(&self) -> Vec<String> {
        Vec::new()
    }
}

/// The L3 reading of socket diagnostics, shared by every backend: a
/// connect stuck in `SYN_SENT` is a network hang; an established connection
/// with bytes the peer never acknowledged is one too; established
/// connections with nothing to read support (but do not by themselves prove)
/// a process blocked waiting for its peer.
pub fn classify_network(diagnostics: &NetworkDiagnostics) -> Option<Classification> {
    let connecting = diagnostics.sockets_in_state(TcpState::SynSent);
    if let Some(socket) = connecting.first() {
        return Some(
            Classification::new(BlockedCategory::Network, 0.95).with_evidence(format!(
                "L3: {} TCP connection attempt(s) stuck in SYN_SENT (e.g. {} → {}): the peer \
                     never answers",
                connecting.len(),
                socket.local.as_deref().unwrap_or("?"),
                socket.remote.as_deref().unwrap_or("?")
            )),
        );
    }
    let established = diagnostics.sockets_in_state(TcpState::Established);
    if let Some(socket) = established.iter().find(|socket| socket.send_queue_bytes.unwrap_or(0) > 0)
    {
        return Some(
            Classification::new(BlockedCategory::Network, 0.85).with_evidence(format!(
                "L3: connection {} → {} has {} byte(s) the peer has not acknowledged",
                socket.local.as_deref().unwrap_or("?"),
                socket.remote.as_deref().unwrap_or("?"),
                socket.send_queue_bytes.unwrap_or(0)
            )),
        );
    }
    if let Some(socket) = diagnostics.stuck_sockets().first() {
        return Some(
            Classification::new(BlockedCategory::Network, 0.85).with_evidence(format!(
                "L3: socket {} looks stuck ({} retransmits in {})",
                socket.summary(),
                socket.retransmits,
                socket.state.name()
            )),
        );
    }
    let idle: Vec<_> =
        established.iter().filter(|socket| socket.recv_queue_bytes == Some(0)).collect();
    if let Some(socket) = idle.first() {
        return Some(
            Classification::new(BlockedCategory::Network, 0.6).with_evidence(format!(
                "L3: {} established connection(s) with nothing to read (e.g. {} → {})",
                idle.len(),
                socket.local.as_deref().unwrap_or("?"),
                socket.remote.as_deref().unwrap_or("?")
            )),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{AddressFamily, Protocol, SocketInfo};

    fn socket(state: TcpState) -> SocketInfo {
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(state)
            .with_local("10.0.0.2:5000")
            .with_remote("10.255.255.1:1234")
    }

    #[test]
    fn syn_sent_is_a_confident_network_hang() {
        let classification =
            classify_network(&NetworkDiagnostics::new(vec![socket(TcpState::SynSent)]))
                .expect("classified");
        assert_eq!(classification.category, BlockedCategory::Network);
        assert!(classification.confidence >= 0.95);
    }

    #[test]
    fn unacknowledged_bytes_and_idle_connections_are_network_evidence() {
        let unacked = socket(TcpState::Established).with_queues(0, 512);
        let classification =
            classify_network(&NetworkDiagnostics::new(vec![unacked])).expect("classified");
        assert!(classification.confidence >= 0.85);

        let idle = socket(TcpState::Established).with_queues(0, 0);
        let classification =
            classify_network(&NetworkDiagnostics::new(vec![idle])).expect("classified");
        assert!(
            classification.confidence < 0.7,
            "idle alone is only supporting evidence"
        );
    }

    #[test]
    fn listening_sockets_say_nothing() {
        assert!(
            classify_network(&NetworkDiagnostics::new(vec![socket(TcpState::Listen)])).is_none()
        );
        assert!(classify_network(&NetworkDiagnostics::empty()).is_none());
    }

    /// `LevelFindings::degraded` is a level that could not run: it carries
    /// the reason (which the engine copies into the bundle's degradation
    /// reasons) and no reading of its own.
    #[test]
    fn findings_of_a_level_that_could_not_run_carry_only_the_reason() {
        let findings = LevelFindings::degraded("L2 unavailable: stack sampler refused");
        assert_eq!(
            findings.degraded,
            vec!["L2 unavailable: stack sampler refused".to_string()]
        );
        assert!(findings.classification.is_none());
        assert!(findings.stacks.is_none());
        assert!(findings.network.is_none());
        assert!(!findings.active);
    }
}
