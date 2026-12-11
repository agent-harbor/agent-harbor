// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux [`DiagnosticBackend`]: `/proc` syscall, wait-channel and
//! descriptor classification for L0/L1 ([`crate::linux`]), repeated
//! `/proc/<pid>/task/*/stack` samples for L2 ([`crate::stack::linux`]), and
//! `sock_diag` / `/proc/net` sockets for L3 ([`crate::network::linux`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_proc_inspect::{LinuxProcessInspector, ProcessInspector};

use super::backend::{DiagnosticBackend, LevelFindings, LevelSession, StackPlan, classify_network};
use crate::budget::DiagnosticBudget;
use crate::category::BlockedCategory;
use crate::classification::Classification;
use crate::error::DiagError;
use crate::evidence::{StackEvidence, ThreadStackSummary};
use crate::linux::l1_wait::L1Classifier;
use crate::network::{
    LinuxNetworkClassifier, NetworkClassifier, NetworkDiagConfig, NetworkDiagError,
};
use crate::progress::{LinuxProgressSampler, ProgressSampler};
use crate::stack::linux::{LinuxStackSampler, StackSampleError};
use crate::stack::{StackClassification, StackWindow, classify_from_window_with};

/// How many frames of a thread's stack the bundle records.
const STACK_FRAMES_RECORDED: usize = 8;

/// The Linux backend. See the module documentation.
pub struct LinuxBackend {
    inspector: LinuxProcessInspector,
    sampler: LinuxProgressSampler,
}

impl Default for LinuxBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxBackend {
    /// The backend over `/proc`.
    pub fn new() -> Self {
        Self {
            inspector: LinuxProcessInspector::new(),
            sampler: LinuxProgressSampler::new(),
        }
    }
}

impl std::fmt::Debug for LinuxBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxBackend").finish()
    }
}

impl DiagnosticBackend for LinuxBackend {
    fn platform(&self) -> &'static str {
        "linux"
    }

    fn inspector(&self) -> &dyn ProcessInspector {
        &self.inspector
    }

    fn progress_sampler(&self) -> &dyn ProgressSampler {
        &self.sampler
    }

    fn session(&self) -> Box<dyn LevelSession> {
        Box::new(LinuxSession {
            classifier: L1Classifier::new(),
            l0: HashMap::new(),
        })
    }
}

struct LinuxSession {
    classifier: L1Classifier,
    l0: HashMap<u32, Classification>,
}

/// CPU use of `pid` between two progress samples, in percent of one CPU.
fn cpu_percent(start: Option<u64>, end: Option<u64>, elapsed: Duration) -> f32 {
    match (start, end) {
        (Some(a), Some(b)) if elapsed > Duration::ZERO => {
            (b.saturating_sub(a) as f64 / 1e6 / elapsed.as_secs_f64() * 100.0) as f32
        }
        _ => 0.0,
    }
}

impl LevelSession for LinuxSession {
    fn level0(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        let classification = self.classifier.classify_l0(pid, budget)?;
        self.l0.insert(pid, classification.clone());
        Ok(LevelFindings::classified(classification))
    }

    fn level1(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        let prior = match self.l0.get(&pid) {
            Some(classification) => classification.clone(),
            None => self.classifier.classify_l0(pid, budget)?,
        };
        Ok(LevelFindings::classified(
            self.classifier.refine_l0(pid, budget, prior)?,
        ))
    }

    fn level2(
        &mut self,
        pid: u32,
        plan: &StackPlan,
        budget: &DiagnosticBudget,
        cancel: &AtomicBool,
    ) -> Result<LevelFindings, DiagError> {
        let sampler = LinuxStackSampler::with_defaults();
        if !sampler.can_sample(pid) {
            return Ok(LevelFindings::degraded(format!(
                "L2 unavailable: /proc/{pid}/task/*/stack is not readable (needs CAP_SYS_ADMIN or \
                 a ptrace-capable caller)"
            )));
        }
        let progress = LinuxProgressSampler::new();
        let cpu_start = progress.sample(pid).ok().map(|s| s.cpu_time_us);
        let started = Instant::now();
        let mut windows: HashMap<u32, StackWindow> = HashMap::new();
        let mut degraded = vec![
            "Linux L2: kernel stacks from /proc (no user-space frames without perf)".to_string(),
        ];
        for round in 0..plan.samples.max(1) {
            if cancel.load(Ordering::Relaxed) || budget.is_expired() {
                degraded.push(format!(
                    "L2 stopped after {round} of {} sampling rounds (budget)",
                    plan.samples
                ));
                break;
            }
            match sampler.sample_all_threads(pid) {
                Ok(samples) => {
                    for sample in samples {
                        windows
                            .entry(sample.thread_id)
                            .or_insert_with(|| StackWindow::new(plan.samples.max(1)))
                            .push(sample);
                    }
                }
                Err(StackSampleError::ProcessNotFound) => {
                    return Err(DiagError::ProcessNotFound(pid));
                }
                Err(error) => {
                    degraded.push(format!("L2 sampling failed: {error:?}"));
                    break;
                }
            }
            if !budget.has_time_for(plan.interval) {
                break;
            }
            std::thread::sleep(plan.interval);
        }
        let cpu = cpu_percent(
            cpu_start,
            progress.sample(pid).ok().map(|s| s.cpu_time_us),
            started.elapsed(),
        );
        if windows.is_empty() {
            // `sample_all_threads` skips a thread it may not read rather
            // than failing, so "no stacks at all" arrives here as success.
            // Say so, instead of handing the ladder a level that ran and
            // found nothing.
            return Ok(LevelFindings::degraded(format!(
                "L2 unavailable: no thread of {pid} yielded a kernel stack (needs \
                 CAP_SYS_ADMIN)"
            )));
        }

        let mut threads = Vec::new();
        let mut verdicts = Vec::new();
        for (tid, window) in &windows {
            let (class, confidence) = classify_from_window_with(
                window,
                cpu,
                window.has_futex_wait(),
                plan.stable_samples,
            );
            verdicts.push((*tid, class, confidence));
            threads.push(ThreadStackSummary {
                thread_id: u64::from(*tid),
                samples: u32::try_from(window.len()).unwrap_or(u32::MAX),
                dominant_share: if window.all_identical() {
                    1.0
                } else {
                    window.average_similarity()
                },
                similarity: window.average_similarity(),
                top_frames: window
                    .latest()
                    .map(|sample| {
                        sample
                            .frames
                            .iter()
                            .take(STACK_FRAMES_RECORDED)
                            .map(|frame| frame.symbol_or_address())
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
        let best = |wanted: StackClassification| {
            verdicts
                .iter()
                .filter(|(_, class, _)| *class == wanted)
                .max_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
                .copied()
        };
        let mut findings = LevelFindings {
            degraded,
            stacks: Some(StackEvidence {
                source: "/proc/<pid>/task/*/stack".to_string(),
                pid,
                threads,
            }),
            ..LevelFindings::default()
        };
        if let Some((tid, _, confidence)) = best(StackClassification::BusyLoop) {
            findings.classification = Some(
                Classification::new(BlockedCategory::BusyLoop, confidence).with_evidence(format!(
                    "L2: thread {tid} shows the same stack in every sample at {cpu:.0}% CPU"
                )),
            );
        } else if let Some((tid, _, confidence)) = best(StackClassification::DeadlockOrContention) {
            findings.classification = Some(
                Classification::new(BlockedCategory::DeadlockOrContention, confidence)
                    .with_evidence(format!(
                        "L2: thread {tid} waits on a futex with a stable stack and no CPU"
                    )),
            );
        } else if cpu > 20.0
            && !verdicts.is_empty()
            && verdicts
                .iter()
                .all(|(_, class, _)| *class == StackClassification::NormalExecution)
        {
            findings.active = true;
        }
        Ok(findings)
    }

    fn level3(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        let classifier = LinuxNetworkClassifier::new(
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
        findings.network = Some(diagnostics);
        Ok(findings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L2's CPU figure is the share of one CPU the process used over the
    /// sampling window, in percent: 500 ms of CPU over 2 s is 25%. Without
    /// both samples, or over no time at all, it claims nothing.
    #[test]
    fn cpu_percent_is_the_share_of_one_cpu_over_the_window() {
        let percent = cpu_percent(Some(1_000_000), Some(1_500_000), Duration::from_secs(2));
        assert!((percent - 25.0).abs() < 1e-3, "{percent}");
        assert!(cpu_percent(None, Some(1_500_000), Duration::from_secs(2)).abs() < f32::EPSILON);
        assert!(cpu_percent(Some(1), Some(2), Duration::ZERO).abs() < f32::EPSILON);
    }

    /// L2 on a live process comes back with its threads' kernel stacks, or
    /// says it is unavailable and why: never empty-handed, as if it had
    /// sampled and found nothing (`specs/Agent-Anti-Halting.md` §
    /// "Diagnostic Escalation Ladder", L2 ≤ 3 s: stack sampling). Which of
    /// the two depends on whether this host lets the caller read
    /// `/proc/<pid>/task/*/stack`; both are checked.
    #[test]
    fn l2_on_a_live_process_reports_stacks_or_why_it_has_none() {
        let pid = std::process::id();
        let plan = StackPlan {
            samples: 2,
            interval: Duration::from_millis(1),
            stable_samples: 2,
        };
        let findings = LinuxBackend::new()
            .session()
            .level2(
                pid,
                &plan,
                &DiagnosticBudget::new(Duration::from_secs(2)),
                &AtomicBool::new(false),
            )
            .expect("L2 on this test process");
        let unavailable =
            findings.degraded.iter().any(|reason| reason.starts_with("L2 unavailable"));
        if unavailable {
            assert!(findings.stacks.is_none(), "{findings:?}");
        } else {
            let stacks = findings
                .stacks
                .as_ref()
                .unwrap_or_else(|| panic!("an available L2 returns stacks: {findings:?}"));
            assert_eq!(stacks.pid, pid, "{findings:?}");
            assert!(!stacks.threads.is_empty(), "{findings:?}");
        }
    }
}
