// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWMA progress scoring over a command's whole process tree.
//!
//! A command is a tree: `cargo build` waits while `rustc` children work, a
//! shell waits while its pipeline runs. Progress is therefore measured on the
//! tree, not on the command's own pid. Per-process counters are cumulative
//! and processes come and go between samples, so the tree's counters are
//! accumulated **monotonically**: each sample adds, per pid, the growth since
//! that pid was last seen (a new pid contributes everything it has done so
//! far), and a pid that exited simply stops contributing. Summing the live
//! tree instead would make every exiting child look like negative progress.
//!
//! The command's output, counted by the caller, joins the CPU, system-call
//! and I/O signals, except while the caller says it is unknown (a process of
//! the tree stopped reporting), when it leaves the score instead of reading
//! as none; the accumulated samples feed the shared
//! [`ProgressWindow`] and [`should_timeout`] logic
//! (`specs/Agent-Anti-Halting.md` § "Progress-Aware Timeouts").

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Instant, SystemTime};

use crate::evidence::ProgressEvidence;
use crate::progress::busy::{BusyCalls, UnitReading};
use crate::progress::{
    ProgressSample, ProgressSampler, ProgressWindow, ScoringConfig, TimeoutDecision, should_timeout,
};

#[derive(Debug, Clone, Copy, Default)]
struct Counters {
    cpu_time_us: u64,
    syscalls: Option<u64>,
    busy_calls: Option<u64>,
    io_bytes: u64,
    network_bytes: u64,
    file_changes: u64,
}

/// Tree-aggregated progress tracking for one diagnosis.
pub(crate) struct TreeProgress {
    window: ProgressWindow,
    /// Per pid: the start time of the process last sampled under it (when the
    /// sampler reports one) and its counters then.
    last_seen: HashMap<u32, (Option<SystemTime>, Counters)>,
    accumulated: Counters,
    syscalls_seen: bool,
    /// Whether any pid reported busy calls
    /// ([`crate::progress::ProgressSample::busy_calls`]), or was judged for
    /// them here.
    busy_seen: bool,
    /// The busy calls of the processes whose sampler counts no busy calls of
    /// its own but counts their system calls (macOS): each process is judged
    /// on its own CPU and calls, never the tree's sum, so one process's calls
    /// do not excuse another's spinning.
    per_process_busy: BusyCalls,
    output: Option<Arc<AtomicU64>>,
    /// The caller's flag: the output counter does not see all the tree
    /// prints ([`crate::DiagnosisRequest::output_unknown`]).
    output_unknown: Option<Arc<AtomicBool>>,
    /// Whether any sample so far was taken while the output was unknown: the
    /// output counted over the window is then not the output printed.
    output_unknown_seen: bool,
    first: Option<(Instant, Counters, u64)>,
    latest: Option<(Instant, Counters, u64)>,
    samples: usize,
}

impl TreeProgress {
    pub(crate) fn new(
        scoring: ScoringConfig,
        output: Option<Arc<AtomicU64>>,
        output_unknown: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            window: ProgressWindow::new(scoring),
            last_seen: HashMap::new(),
            accumulated: Counters::default(),
            syscalls_seen: false,
            busy_seen: false,
            per_process_busy: BusyCalls::new(),
            output,
            output_unknown,
            output_unknown_seen: false,
            first: None,
            latest: None,
            samples: 0,
        }
    }

    /// Sample every pid of the tree once and push the accumulated sample.
    /// Pids that cannot be sampled (exited, refused) are skipped; `pids` is
    /// the tree as it is now (the engine re-reads it before each sample), so
    /// a child that started since the last sample contributes what it did.
    pub(crate) fn sample(&mut self, sampler: &dyn ProgressSampler, pids: &[u32]) {
        let mut per_process = HashMap::new();
        for &pid in pids {
            let Ok(sample) = sampler.sample(pid) else {
                continue;
            };
            let now = Counters {
                cpu_time_us: sample.cpu_time_us,
                syscalls: sample.syscall_count,
                busy_calls: sample.busy_calls,
                io_bytes: sample.io_bytes,
                network_bytes: sample.network_bytes,
                file_changes: sample.file_changes_count,
            };
            // A pid recycled since the last sample names a new process: it
            // contributes everything it has done, like any new pid, rather
            // than having the exited process's counters subtracted from it.
            let previous = self.last_seen.insert(pid, (sample.process_started_at, now));
            let recycled =
                previous.is_some_and(|(started, _)| started != sample.process_started_at);
            let before = match previous {
                Some((started, counters)) if started == sample.process_started_at => counters,
                _ => Counters::default(),
            };
            let total = &mut self.accumulated;
            total.cpu_time_us += now.cpu_time_us.saturating_sub(before.cpu_time_us);
            total.io_bytes += now.io_bytes.saturating_sub(before.io_bytes);
            total.network_bytes += now.network_bytes.saturating_sub(before.network_bytes);
            total.file_changes += now.file_changes.saturating_sub(before.file_changes);
            if let Some(syscalls) = now.syscalls {
                self.syscalls_seen = true;
                let grown = syscalls.saturating_sub(before.syscalls.unwrap_or(0));
                total.syscalls = Some(total.syscalls.unwrap_or(0) + grown);
            }
            match (now.busy_calls, now.syscalls) {
                (Some(busy), _) => {
                    self.busy_seen = true;
                    let grown = busy.saturating_sub(before.busy_calls.unwrap_or(0));
                    total.busy_calls = Some(total.busy_calls.unwrap_or(0) + grown);
                }
                // A recycled pid is left out once, so it is anchored afresh
                // instead of being judged against the process before it.
                (None, Some(calls)) if !recycled => {
                    per_process.insert(
                        pid,
                        UnitReading {
                            cpu_us: now.cpu_time_us,
                            calls,
                        },
                    );
                }
                (None, _) => {}
            }
        }
        let at = Instant::now();
        if !per_process.is_empty() {
            self.busy_seen = true;
        }
        let threshold = self.window.config().busyloop_syscall_threshold;
        let judged_here = self.per_process_busy.advance(at, &per_process, threshold);
        let output = self.output.as_ref().map_or(0, |counter| counter.load(Ordering::Relaxed));
        let output_unknown =
            self.output_unknown.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed));
        self.output_unknown_seen |= output_unknown;
        let accumulated = self.accumulated;
        let busy_calls = self
            .busy_seen
            .then(|| accumulated.busy_calls.unwrap_or(0).saturating_add(judged_here));
        self.window.push(
            ProgressSample::builder()
                .timestamp(at)
                .cpu_time_us(accumulated.cpu_time_us)
                .syscall_count(if self.syscalls_seen {
                    accumulated.syscalls
                } else {
                    None
                })
                .busy_calls(busy_calls)
                .io_bytes(accumulated.io_bytes)
                .network_bytes(accumulated.network_bytes)
                .file_changes_count(accumulated.file_changes)
                .output_bytes(output)
                .output_unknown(output_unknown)
                .build(),
        );
        if self.first.is_none() {
            self.first = Some((at, accumulated, output));
        }
        self.latest = Some((at, accumulated, output));
        self.samples += 1;
    }

    /// Whether any sample so far was taken while the output was unknown.
    pub(crate) fn output_unknown_seen(&self) -> bool {
        self.output_unknown_seen
    }

    /// How long ago the first sample was taken, or `None` before it.
    pub(crate) fn observed_for(&self) -> Option<std::time::Duration> {
        self.first.map(|(at, _, _)| at.elapsed())
    }

    /// The timeout decision the samples so far support.
    pub(crate) fn decision(&self) -> TimeoutDecision {
        should_timeout(&self.window)
    }

    /// Whether the samples show forward progress worth extending the
    /// deadline for.
    pub(crate) fn is_progressing(&self) -> bool {
        matches!(self.decision(), TimeoutDecision::ExtendDeadline(_))
    }

    /// The evidence record, or `None` before two samples.
    pub(crate) fn evidence(&self) -> Option<ProgressEvidence> {
        let ((start, first, first_output), (end, last, last_output)) = (self.first?, self.latest?);
        if self.samples < 2 {
            return None;
        }
        Some(ProgressEvidence {
            samples: self.samples,
            score: self.window.compute_score().total,
            decision: self.decision().description().to_string(),
            cpu_time_ms: last.cpu_time_us.saturating_sub(first.cpu_time_us) / 1_000,
            syscalls: match (first.syscalls, last.syscalls) {
                (Some(a), Some(b)) => Some(b.saturating_sub(a)),
                (None, Some(b)) => Some(b),
                _ => None,
            },
            io_bytes: last.io_bytes.saturating_sub(first.io_bytes),
            output_bytes: last_output.saturating_sub(first_output),
            output_unknown: self.output_unknown_seen,
            window_ms: u64::try_from(end.saturating_duration_since(start).as_millis())
                .unwrap_or(u64::MAX),
        })
    }

    /// A one-line description of the progress seen.
    pub(crate) fn describe(&self) -> String {
        match self.evidence() {
            Some(evidence) => format!(
                "forward progress over {} ms: score {:.2} ({} ms CPU, {} system calls, {} bytes of \
                 file I/O, {})",
                evidence.window_ms,
                evidence.score,
                evidence.cpu_time_ms,
                evidence.syscalls.map_or_else(|| "?".to_string(), |s| s.to_string()),
                evidence.io_bytes,
                evidence.describe_output()
            ),
            None => "not enough progress samples".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::SamplerError;
    use std::sync::Mutex;

    /// A sampler answering from a script of per-pid samples.
    struct Scripted(Mutex<HashMap<u32, Vec<ProgressSample>>>);

    impl ProgressSampler for Scripted {
        fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
            let mut script = self.0.lock().unwrap_or_else(|p| p.into_inner());
            match script.get_mut(&pid) {
                Some(samples) if !samples.is_empty() => Ok(samples.remove(0)),
                _ => Err(SamplerError::ProcessNotFound(pid)),
            }
        }
    }

    fn io(bytes: u64) -> ProgressSample {
        ProgressSample::builder()
            .io_bytes(bytes)
            .syscall_count(Some(bytes / 100))
            .build()
    }

    /// A child that exits between samples does not read as negative
    /// progress, and a child that appears contributes what it did.
    #[test]
    fn exiting_and_new_children_accumulate_monotonically() {
        let sampler = Scripted(Mutex::new(HashMap::from([
            (1, vec![io(1_000), io(1_000), io(1_000)]),
            // pid 2 exits after the first sample.
            (2, vec![io(500_000)]),
            // pid 3 appears at the second sample.
            (3, vec![io(200_000), io(400_000)]),
        ])));
        let mut progress = TreeProgress::new(ScoringConfig::default(), None, None);
        progress.sample(&sampler, &[1, 2]);
        progress.sample(&sampler, &[1, 2, 3]);
        progress.sample(&sampler, &[1, 3]);
        let evidence = progress.evidence().expect("evidence");
        assert_eq!(evidence.samples, 3);
        assert_eq!(evidence.io_bytes, 400_000, "{evidence:?}");
        assert!(progress.is_progressing(), "{:?}", progress.decision());
    }

    /// A pid recycled between samples names a new process: its counters
    /// count from zero instead of being differenced against the exited
    /// process's (which, larger, would read as no activity at all).
    #[test]
    fn a_recycled_pid_is_a_new_process_not_negative_progress() {
        let first_start = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let reused_start = first_start + std::time::Duration::from_secs(60);
        let sample = |bytes: u64, started: SystemTime| {
            ProgressSample::builder().io_bytes(bytes).process_started_at(started).build()
        };
        let sampler = Scripted(Mutex::new(HashMap::from([(
            1,
            vec![
                sample(900_000, first_start),
                sample(900_000, first_start),
                // pid 1 now names another process that wrote 300 KB so far.
                sample(300_000, reused_start),
            ],
        )])));
        let mut progress = TreeProgress::new(ScoringConfig::default(), None, None);
        for _ in 0..3 {
            progress.sample(&sampler, &[1]);
        }
        let evidence = progress.evidence().expect("evidence");
        assert_eq!(
            evidence.io_bytes, 300_000,
            "the new process's I/O is progress: {evidence:?}"
        );
    }

    /// No activity anywhere in the tree is not progress.
    #[test]
    fn a_quiescent_tree_is_not_progressing() {
        let sampler = Scripted(Mutex::new(HashMap::from([(1, vec![io(10); 4])])));
        let mut progress = TreeProgress::new(ScoringConfig::default(), None, None);
        for _ in 0..4 {
            progress.sample(&sampler, &[1]);
        }
        assert!(!progress.is_progressing(), "{:?}", progress.decision());
    }

    /// Output counted by the caller is a progress signal.
    #[test]
    fn output_growth_counts_as_progress() {
        let sampler = Scripted(Mutex::new(HashMap::from([(1, vec![io(0); 3])])));
        let output = Arc::new(AtomicU64::new(0));
        let mut progress = TreeProgress::new(ScoringConfig::default(), Some(output.clone()), None);
        progress.sample(&sampler, &[1]);
        output.store(40_000, Ordering::Relaxed);
        progress.sample(&sampler, &[1]);
        assert!(progress.is_progressing(), "{:?}", progress.decision());
        assert_eq!(progress.evidence().map(|e| e.output_bytes), Some(40_000));
    }

    /// The busy calls the sampler counts add up over the tree like its
    /// other counters: while the output is unknown, a tree with any is
    /// progressing. With the output known, the same tree is judged by the
    /// score and is not.
    #[test]
    fn unknown_output_busy_calls_of_the_tree_are_progress() {
        let decide = |unknown: bool| {
            let busy = |us: u64, calls: u64| {
                ProgressSample::builder().cpu_time_us(us).busy_calls(Some(calls)).build()
            };
            let sampler = Scripted(Mutex::new(HashMap::from([
                // Spins: CPU, no busy call.
                (1, vec![busy(0, 10), busy(400_000, 10)]),
                // Computes and writes: busy calls.
                (2, vec![busy(0, 3), busy(300_000, 9)]),
            ])));
            let mut progress = TreeProgress::new(
                ScoringConfig::default(),
                None,
                Some(Arc::new(AtomicBool::new(unknown))),
            );
            progress.sample(&sampler, &[1, 2]);
            progress.sample(&sampler, &[1, 2]);
            progress.decision()
        };
        assert!(
            matches!(decide(true), TimeoutDecision::ExtendDeadline(_)),
            "{:?}",
            decide(true)
        );
        assert_eq!(decide(false), TimeoutDecision::TriggerDiagnosis);
    }

    /// Where the sampler counts no busy calls but counts system calls
    /// (macOS), each process is judged on its own CPU and calls: a process
    /// that spins beside one that makes calls without CPU is no work, and a
    /// process that does both is.
    #[test]
    fn unknown_output_per_process_judgement_never_mixes_processes() {
        let decide = |second: [(u64, u64); 2]| {
            let calls = |us: u64, syscalls: u64| {
                ProgressSample::builder().cpu_time_us(us).syscall_count(Some(syscalls)).build()
            };
            let sampler = Scripted(Mutex::new(HashMap::from([
                (1, vec![calls(0, 0), calls(second[0].0, second[0].1)]),
                (2, vec![calls(0, 0), calls(second[1].0, second[1].1)]),
            ])));
            let mut progress = TreeProgress::new(
                ScoringConfig::default(),
                None,
                Some(Arc::new(AtomicBool::new(true))),
            );
            progress.sample(&sampler, &[1, 2]);
            // Longer than the shortest interval a process is judged over.
            std::thread::sleep(
                crate::progress::busy::MIN_BUSY_INTERVAL + std::time::Duration::from_millis(50),
            );
            progress.sample(&sampler, &[1, 2]);
            progress.decision()
        };
        // Pid 1 spins, pid 2 makes 5000 calls with no CPU: the tree's sums
        // would read as work, the processes do not.
        assert_eq!(
            decide([(1_000_000, 0), (0, 5_000)]),
            TimeoutDecision::TriggerDiagnosis
        );
        // Pid 2 computes and makes the calls.
        assert!(matches!(
            decide([(0, 0), (1_000_000, 5_000)]),
            TimeoutDecision::ExtendDeadline(_)
        ));
    }

    /// While the caller says the output is unknown (a process of the tree
    /// stopped reporting), the evidence and its description say so instead
    /// of reporting the bytes counted, which would read as the command
    /// printing nothing; and the work the tree does still counts.
    #[test]
    fn unknown_output_is_described_as_unknown_never_as_no_output() {
        let sampler = Scripted(Mutex::new(HashMap::from([(
            1,
            vec![io(0), io(400_000), io(800_000)],
        )])));
        let output = Arc::new(AtomicU64::new(0));
        let unknown = Arc::new(AtomicBool::new(false));
        let mut progress = TreeProgress::new(
            ScoringConfig::default(),
            Some(output.clone()),
            Some(unknown.clone()),
        );
        progress.sample(&sampler, &[1]);
        unknown.store(true, Ordering::Relaxed);
        progress.sample(&sampler, &[1]);
        progress.sample(&sampler, &[1]);
        let evidence = progress.evidence().expect("evidence");
        assert!(evidence.output_unknown, "{evidence:?}");
        let description = progress.describe();
        assert!(description.contains("output unknown"), "{description}");
        assert!(!description.contains("bytes of output"), "{description}");
        assert!(progress.is_progressing(), "{:?}", progress.decision());
    }
}
