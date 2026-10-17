// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS [`DiagnosticBackend`]: libproc snapshots for L0/L1
//! ([`crate::macos`]), `sample(1)` stacks for L2 ([`crate::stack::macos`]),
//! and `proc_pidfdinfo` sockets for L3 ([`crate::network::macos`]).

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ah_proc_inspect::{MacosProcessInspector, ProcessInspector};

use super::backend::{DiagnosticBackend, LevelFindings, LevelSession, StackPlan, classify_network};
use crate::budget::DiagnosticBudget;
use crate::error::DiagError;
use crate::evidence::{StackEvidence, ThreadStackSummary};
use crate::macos::l1_fd::{ActivityKind, activity_kind};
use crate::macos::l2_stack::{STACK_WINDOW_SAMPLES, classify_stacks};
use crate::macos::{
    ActivityDelta, L1_INTERVAL, MACOS_DEGRADED_NOTE, MacosClassifier, ProcessSnapshot,
};
use crate::network::{
    MacosNetworkClassifier, NetworkClassifier, NetworkDiagConfig, NetworkDiagError,
};
use crate::progress::{MacosProgressSampler, ProgressSampler};
use crate::stack::macos::{
    MIN_L2_BUDGET, MacosStackObservation, MacosStackSampler, SampleToolError, thread_window,
};

/// How many frames of a thread's dominant stack the bundle records.
const STACK_FRAMES_RECORDED: usize = 8;

/// The macOS backend. See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct MacosBackend {
    inspector: MacosProcessInspector,
    sampler: MacosProgressSampler,
    stacks: MacosStackSampler,
}

impl MacosBackend {
    /// The backend with the system `sample(1)`.
    pub fn new() -> Self {
        Self::default()
    }

    /// The backend with a specific stack sampler (tests point it at a
    /// missing `sample` binary to exercise the degraded path).
    pub fn with_stack_sampler(stacks: MacosStackSampler) -> Self {
        Self {
            stacks,
            ..Self::default()
        }
    }
}

impl DiagnosticBackend for MacosBackend {
    fn platform(&self) -> &'static str {
        "macos"
    }

    fn inspector(&self) -> &dyn ProcessInspector {
        &self.inspector
    }

    fn progress_sampler(&self) -> &dyn ProgressSampler {
        &self.sampler
    }

    fn session(&self) -> Box<dyn LevelSession> {
        Box::new(MacosSession {
            stacks: self.stacks.clone(),
            first: HashMap::new(),
            latest: HashMap::new(),
            delta: None,
        })
    }

    fn standing_limitations(&self) -> Vec<String> {
        vec![MACOS_DEGRADED_NOTE.to_string()]
    }
}

struct MacosSession {
    stacks: MacosStackSampler,
    first: HashMap<u32, ProcessSnapshot>,
    latest: HashMap<u32, ProcessSnapshot>,
    delta: Option<ActivityDelta>,
}

fn snapshot_findings(snapshot: &ProcessSnapshot) -> Vec<String> {
    snapshot
        .fds_unavailable
        .as_ref()
        .map(|reason| vec![format!("descriptor inventory unavailable: {reason}")])
        .unwrap_or_default()
}

fn stack_evidence(pid: u32, observation: &MacosStackObservation) -> StackEvidence {
    StackEvidence {
        source: "sample(1)".to_string(),
        pid,
        threads: observation
            .report
            .threads
            .iter()
            .map(|thread| ThreadStackSummary {
                thread_id: thread.thread_id,
                samples: thread.samples,
                dominant_share: thread.dominant_share(),
                similarity: thread_window(thread, STACK_WINDOW_SAMPLES).average_similarity(),
                top_frames: thread
                    .dominant()
                    .map(|path| {
                        path.frames
                            .iter()
                            .take(STACK_FRAMES_RECORDED)
                            .map(|frame| frame.display())
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect(),
    }
}

impl LevelSession for MacosSession {
    fn level0(&mut self, pid: u32, _budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        let snapshot = ProcessSnapshot::capture(pid)?;
        let mut findings = LevelFindings::classified(MacosClassifier::classify_l0(&snapshot));
        findings.degraded = snapshot_findings(&snapshot);
        self.first.insert(pid, snapshot.clone());
        self.latest.insert(pid, snapshot);
        Ok(findings)
    }

    fn level1(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        let first = match self.first.get(&pid) {
            Some(snapshot) => snapshot.clone(),
            None => ProcessSnapshot::capture(pid)?,
        };
        // Spend at most half the level's budget waiting, so the read itself
        // and the classification fit.
        let interval = L1_INTERVAL.min(budget.remaining_or_zero() / 2);
        let Some(second) = MacosClassifier::second_snapshot(&first, interval, budget)? else {
            return Ok(LevelFindings::degraded(
                "L1 skipped: the remaining budget could not fit a second snapshot",
            ));
        };
        let delta = ActivityDelta::between(&first, &second);
        let mut findings = LevelFindings::classified(MacosClassifier::classify_l1(&first, &second));
        findings.active = activity_kind(&delta) == ActivityKind::Working;
        findings.degraded = snapshot_findings(&second);
        self.delta = Some(delta);
        self.latest.insert(pid, second);
        Ok(findings)
    }

    fn level2(
        &mut self,
        pid: u32,
        plan: &StackPlan,
        budget: &DiagnosticBudget,
        cancel: &AtomicBool,
    ) -> Result<LevelFindings, DiagError> {
        let remaining = budget.remaining_or_zero();
        if remaining < MIN_L2_BUDGET {
            return Ok(LevelFindings::degraded(format!(
                "L2 skipped: sample(1) needs at least {} ms, {} ms of budget remained",
                MIN_L2_BUDGET.as_millis(),
                remaining.as_millis()
            )));
        }
        let observation = match self.stacks.sample(pid, plan.interval, remaining, cancel) {
            Ok(observation) => observation,
            Err(SampleToolError::ProcessNotFound(pid)) => {
                return Err(DiagError::ProcessNotFound(pid));
            }
            Err(error) => {
                return Ok(LevelFindings::degraded(format!(
                    "L2 unavailable: {error}; classification rests on L0/L1 evidence"
                )));
            }
        };
        // The descriptor inventory as it is now, after the sampling second.
        let snapshot = match ProcessSnapshot::capture(pid) {
            Ok(snapshot) => snapshot,
            Err(DiagError::ProcessNotFound(pid)) => return Err(DiagError::ProcessNotFound(pid)),
            Err(_) => match self.latest.get(&pid) {
                Some(snapshot) => snapshot.clone(),
                None => {
                    return Ok(LevelFindings::degraded(
                        "L2: the process could not be re-read after sampling",
                    ));
                }
            },
        };
        let verdict = classify_stacks(&snapshot, self.delta.as_ref(), &observation);
        let classification = verdict.classification.map(|classification| {
            classification.with_evidence(observation.degraded_reason.clone())
        });
        Ok(LevelFindings {
            classification,
            degraded: vec![observation.degraded_reason.clone()],
            stacks: Some(stack_evidence(pid, &observation)),
            network: None,
            active: verdict.active,
        })
    }

    fn level3(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        let classifier = MacosNetworkClassifier::with_config(
            NetworkDiagConfig::default()
                .with_time_budget(budget.remaining_or_zero().max(Duration::from_millis(1))),
        );
        let diagnostics = match classifier.diagnose(pid) {
            Ok(diagnostics) => diagnostics,
            Err(NetworkDiagError::ProcessNotFound(pid)) => {
                return Err(DiagError::ProcessNotFound(pid));
            }
            Err(error) => {
                return Ok(LevelFindings::degraded(format!(
                    "L3 socket inspection failed: {error}"
                )));
            }
        };
        let mut findings = LevelFindings {
            classification: classify_network(&diagnostics),
            ..LevelFindings::default()
        };
        if diagnostics.truncated {
            findings.degraded.push(format!(
                "L3: {} of {} sockets inspected",
                diagnostics.sockets.len(),
                diagnostics.total_count
            ));
        }
        findings.degraded.push(
            "macOS L3: no retransmission or RTT counters without private frameworks".to_string(),
        );
        findings.network = Some(diagnostics);
        Ok(findings)
    }
}
