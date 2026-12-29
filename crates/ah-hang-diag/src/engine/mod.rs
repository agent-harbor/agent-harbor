// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`HangDiagnosticEngine`]: the diagnostic escalation ladder
//! (`specs/Agent-Anti-Halting.md` § "Diagnostic Escalation Ladder").
//!
//! Given a command that ran past its deadline, the engine looks at it in
//! increasingly expensive ways and stops as soon as it knows enough:
//!
//! | Level | Budget | What it does |
//! | --- | --- | --- |
//! | L0 | ≤ 200 ms | process tree, a quick classification of each process, focus selection, first progress sample |
//! | L1 | ≤ 1 s | per-thread wait analysis of the focus process; second progress sample — a progressing command ends here |
//! | L2 | ≤ 3 s | stack sampling (stack similarity), runtime probes |
//! | L3 | ≤ 10 s | socket inspection |
//!
//! Every level's budget is clamped to what remains of the incident's hard
//! cap ([`EngineConfig::total_budget`], 5 s by default), and escalation stops
//! once a level reaches [`EngineConfig::early_stop_confidence`] (0.9). What a
//! level looks at is the platform [`DiagnosticBackend`]'s business — Linux
//! `/proc` or macOS libproc and `sample(1)` — while the ladder, the focus
//! selection over the process tree, the EWMA progress scoring
//! (`progress`), the runtime probes and the evidence bundle are the same
//! everywhere.
//!
//! # Progress, not just classification
//!
//! A command still doing useful work must not be concluded stalled. The
//! engine samples the tree's CPU, system calls, file I/O and the caller's
//! output counter across the ladder and feeds them to the shared EWMA scorer;
//! when the request is progress-aware and the scorer (or L2's varying stacks)
//! says the command is progressing, the diagnosis ends with
//! [`Verdict::Progressing`] and the caller extends the deadline instead of
//! concluding. A request for the full ladder
//! ([`DiagnosisRequest::full_ladder`]) does not end there: the ladder runs
//! on for the full classification, and the verdict is still
//! [`Verdict::Progressing`] when any level saw progress.
//!
//! # Never on the control path
//!
//! [`HangDiagnosticEngine::diagnose`] is synchronous and can take seconds; it
//! must run on a thread of its own (`specs/Agent-Anti-Halting.md` § "Evidence
//! Collection Must Not Block Recovery", § "Isolation Between Diagnostic and
//! Control Paths"). It shares no mutable state with its caller: it reports
//! progress through the `observer` callback (diagnostic detail —
//! [`DiagnosisProgress::ladder_event`] is always an escalation step, never a
//! conclusion), reads the caller's output counter, and returns the outcome.
//! A `cancel` flag stops it between levels and kills an external sampler.
//!
//! # Platforms
//!
//! [`HangDiagnosticEngine::for_current_platform`] selects the macOS or
//! Linux backend; on other platforms it uses one that answers
//! [`DiagError::UnsupportedPlatform`]. [`MockBackend`] scripts the ladder
//! for tests.

mod backend;
mod config;
mod focus;
pub mod mock;
mod progress;
mod request;

#[cfg(target_os = "linux")]
mod linux_backend;
#[cfg(target_os = "macos")]
mod macos_backend;

#[cfg(test)]
mod tests;
#[cfg(all(test, target_os = "linux"))]
mod tests_linux;
#[cfg(all(test, target_os = "macos"))]
mod tests_macos;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use ah_proc_inspect::ProcessInspector;
use ah_proc_inspect::{InspectError, ProcessInfo};

pub use backend::{DiagnosticBackend, LevelFindings, LevelSession, StackPlan, classify_network};
pub use config::{
    DEFAULT_EARLY_STOP_CONFIDENCE, DEFAULT_MAX_TREE_PROCESSES, DEFAULT_PROGRESS_WINDOW,
    DEFAULT_STACK_SAMPLE_WINDOW, DEFAULT_STACK_SAMPLES, DEFAULT_TOTAL_BUDGET, EngineConfig,
};
#[cfg(target_os = "linux")]
pub use linux_backend::LinuxBackend;
#[cfg(target_os = "macos")]
pub use macos_backend::MacosBackend;
pub use mock::MockBackend;
pub use request::{DiagnosisOutcome, DiagnosisProgress, DiagnosisRequest, Verdict};

use crate::budget::DiagnosticBudget;
use crate::category::BlockedCategory;
use crate::classification::Classification;
use crate::error::DiagError;
use crate::evidence::{DiagnosticLevel, HangEvidenceBundle, LevelRecord, OutputSample};
use crate::interactive::InteractivePatternMatcher;
use crate::remediation::get_remediation_actions;
use crate::runtime::RuntimeProbeRegistry;
use focus::{Candidate, select, shape};
use progress::TreeProgress;

/// The most processes of a tree recorded in a bundle.
const MAX_BUNDLE_PROCESSES: usize = 64;

/// The most descriptors of the focus process recorded in a bundle.
const MAX_BUNDLE_DESCRIPTORS: usize = 64;

/// The longest a runtime probe may take.
const MAX_PROBE_TIME: Duration = Duration::from_secs(2);

/// Lines of output kept at the head and tail of the bundle's sample.
const OUTPUT_HEAD_LINES: usize = 10;
const OUTPUT_TAIL_LINES: usize = 20;

/// The diagnostic escalation ladder. See the module documentation.
pub struct HangDiagnosticEngine {
    backend: Arc<dyn DiagnosticBackend>,
    probes: Arc<RuntimeProbeRegistry>,
    config: EngineConfig,
    prompts: InteractivePatternMatcher,
}

impl std::fmt::Debug for HangDiagnosticEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HangDiagnosticEngine")
            .field("platform", &self.backend.platform())
            .field("config", &self.config)
            .finish()
    }
}

/// A backend for platforms without a diagnostic implementation: every
/// read answers `UnsupportedPlatform`, so a diagnosis fails with
/// [`DiagError::UnsupportedPlatform`] instead of pretending the process is
/// gone.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct UnsupportedBackend {
    inspector: UnsupportedInspector,
    sampler: crate::progress::RealSampler,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct UnsupportedInspector;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl ProcessInspector for UnsupportedInspector {
    fn get_process_info(&self, _pid: u32) -> Result<ProcessInfo, InspectError> {
        Err(InspectError::UnsupportedPlatform)
    }
    fn enumerate_threads(
        &self,
        _pid: u32,
    ) -> Result<Vec<ah_proc_inspect::ThreadInfo>, InspectError> {
        Err(InspectError::UnsupportedPlatform)
    }
    fn enumerate_fds(&self, _pid: u32) -> Result<Vec<ah_proc_inspect::FdInfo>, InspectError> {
        Err(InspectError::UnsupportedPlatform)
    }
    fn get_process_tree(&self, _pid: u32) -> Result<Vec<ProcessInfo>, InspectError> {
        Err(InspectError::UnsupportedPlatform)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct UnsupportedSession;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl LevelSession for UnsupportedSession {
    fn level0(
        &mut self,
        _pid: u32,
        _budget: &DiagnosticBudget,
    ) -> Result<LevelFindings, DiagError> {
        Err(DiagError::UnsupportedPlatform)
    }
    fn level1(
        &mut self,
        _pid: u32,
        _budget: &DiagnosticBudget,
    ) -> Result<LevelFindings, DiagError> {
        Err(DiagError::UnsupportedPlatform)
    }
    fn level2(
        &mut self,
        _pid: u32,
        _plan: &StackPlan,
        _budget: &DiagnosticBudget,
        _cancel: &AtomicBool,
    ) -> Result<LevelFindings, DiagError> {
        Err(DiagError::UnsupportedPlatform)
    }
    fn level3(
        &mut self,
        _pid: u32,
        _budget: &DiagnosticBudget,
    ) -> Result<LevelFindings, DiagError> {
        Err(DiagError::UnsupportedPlatform)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl DiagnosticBackend for UnsupportedBackend {
    fn platform(&self) -> &'static str {
        std::env::consts::OS
    }
    fn inspector(&self) -> &dyn ProcessInspector {
        &self.inspector
    }
    fn progress_sampler(&self) -> &dyn crate::progress::ProgressSampler {
        &self.sampler
    }
    fn session(&self) -> Box<dyn LevelSession> {
        Box::new(UnsupportedSession)
    }
}

/// Combine what an earlier level concluded with what a later one found.
///
/// Agreement keeps the higher confidence and both levels' evidence; a
/// disagreement is settled by confidence, and the loser's reading is kept in
/// the evidence rather than silently dropped.
///
/// [`BlockedCategory::Unknown`] is the one reading that never wins on
/// confidence, **in either direction**. "I am certain it is not any of
/// these" is not an answer, and a level can reach it with a high number
/// honestly: Linux's L1 aggregates its per-thread readings by how far they
/// agree, so a single-threaded process in no syscall at all gives `Unknown`
/// at 100% — which, taken as a verdict, both discards the other level's
/// real reading and (through [`HangDiagnosticEngine`]'s early stop) ends the
/// ladder before L2's stacks and L3's sockets ever run.
///
/// So an `Unknown` arriving over a named reading is recorded as evidence and
/// nothing more, and a named reading arriving over an `Unknown` supersedes
/// it whatever the two confidences are. Guarding only the first direction
/// would leave the defect in place one step further along: the ladder would
/// go on climbing (the early stop no longer trips on `Unknown`), L1, L2 and
/// L3 would each name the category, and the conclusion would still be
/// `Unknown` with every one of those readings demoted to an evidence line.
pub fn merge_classifications(
    prior: Classification,
    later: Classification,
    level: DiagnosticLevel,
) -> Classification {
    let tag = |category: BlockedCategory, confidence: f32| {
        format!(
            "{level} read it as {} ({:.0}%)",
            category.code(),
            confidence * 100.0
        )
    };
    if later.category == BlockedCategory::Unknown && prior.category != BlockedCategory::Unknown {
        let mut merged = prior;
        merged.evidence.push(format!(
            "{} — nothing it could name, so the earlier reading stands",
            tag(later.category, later.confidence)
        ));
        return merged;
    }
    if prior.category == BlockedCategory::Unknown && later.category != BlockedCategory::Unknown {
        let mut merged = later;
        let mut evidence = prior.evidence;
        evidence.push(format!(
            "superseded the earlier reading {} ({:.0}%), which named nothing",
            prior.category.code(),
            prior.confidence * 100.0
        ));
        evidence.extend(merged.evidence);
        merged.evidence = evidence;
        return merged;
    }
    if later.category == prior.category {
        let mut merged = if later.confidence >= prior.confidence {
            later.clone()
        } else {
            prior.clone()
        };
        merged.confidence = prior.confidence.max(later.confidence);
        let mut evidence = prior.evidence;
        for line in later.evidence {
            if !evidence.contains(&line) {
                evidence.push(line);
            }
        }
        merged.evidence = evidence;
        if merged.threads.is_empty() {
            merged.threads = if later.threads.is_empty() {
                prior.threads
            } else {
                later.threads
            };
        }
        merged
    } else if later.confidence >= prior.confidence {
        let note = format!(
            "superseded the earlier reading {} ({:.0}%)",
            prior.category.code(),
            prior.confidence * 100.0
        );
        let mut merged = later;
        let mut evidence = prior.evidence;
        evidence.push(note);
        evidence.extend(merged.evidence);
        merged.evidence = evidence;
        merged
    } else {
        let mut merged = prior;
        merged.evidence.push(format!(
            "{} — not enough to change the reading",
            tag(later.category, later.confidence)
        ));
        merged
    }
}

/// The share of one core the command's tree must use over the progress
/// window for a busy loop.
const BUSY_LOOP_CPU: f64 = 0.8;
/// The share of one core that counts as a full core's demand when the tree
/// made no system call over the window, so it never blocked: the host, not
/// the loop, held it below a full core.
const BUSY_LOOP_DEMAND_CPU: f64 = 0.1;
/// The share of one core under which the tree waits rather than works.
const IDLE_CPU: f64 = 0.05;
/// The highest confidence a set-aside busy-loop reading keeps as
/// `WaitingForEvent`, and as `Unknown`.
const WAITING_CAP: f32 = 0.6;
const UNDECIDED_CAP: f32 = 0.4;

/// Keep a `BusyLoop` reading only on what makes one
/// (`specs/Agent-Anti-Halting.md` § "What a busy loop is", the operator's
/// ruling of 2026-12-10): the tree used close to a full core over the
/// progress window (or wanted one, having never blocked), and L2's stack
/// sampling itself named a busy loop: the platform's stack classifier, which
/// judges the hot thread, saw it stay in one place at a busy loop's CPU.
/// Otherwise the reading is set aside: a tree at under
/// 5% of a core waits (`WaitingForEvent`), and any other stays `Unknown` at
/// lower confidence. The evidence says which condition was missing.
fn settle_busy_loop(report: &mut Report, progress: &TreeProgress) {
    if report.classification.category != BlockedCategory::BusyLoop {
        return;
    }
    let measured = progress.evidence().filter(|evidence| evidence.window_ms > 0);
    #[allow(clippy::cast_precision_loss)]
    let cpu = measured
        .as_ref()
        .map(|evidence| evidence.cpu_time_ms as f64 / evidence.window_ms as f64);
    let never_blocked = measured.as_ref().is_some_and(|evidence| evidence.syscalls == Some(0));
    let high_cpu = cpu
        .is_some_and(|cpu| cpu >= BUSY_LOOP_CPU || (never_blocked && cpu >= BUSY_LOOP_DEMAND_CPU));
    if high_cpu && report.stack_busy_loop {
        return;
    }
    let observed = match (&measured, cpu) {
        (Some(evidence), Some(cpu)) => format!(
            "the command used {} ms of CPU over {} ms ({:.0}% of a core)",
            evidence.cpu_time_ms,
            evidence.window_ms,
            cpu * 100.0
        ),
        _ => "the command's CPU was not measured".to_string(),
    };
    let (category, cap, why) = if cpu.is_some_and(|cpu| cpu < IDLE_CPU) {
        (
            BlockedCategory::WaitingForEvent,
            WAITING_CAP,
            "it waits, waking up now and then; a busy loop uses a full core",
        )
    } else if !high_cpu {
        (
            BlockedCategory::Unknown,
            UNDECIDED_CAP,
            "not close to a full core, which a busy loop uses",
        )
    } else {
        (
            BlockedCategory::Unknown,
            UNDECIDED_CAP,
            "its stacks were not seen to stay in one place (L2 did not sample them, or they \
             moved)",
        )
    };
    let classification = &mut report.classification;
    classification.evidence.push(format!(
        "the busy-loop reading ({:.0}%) is set aside: {observed}; {why}",
        classification.confidence * 100.0
    ));
    classification.category = category;
    classification.confidence = classification.confidence.min(cap);
    for thread in &mut classification.threads {
        if thread.category == BlockedCategory::BusyLoop {
            thread.category = category;
        }
    }
}

/// Bundle pieces accumulated across the ladder.
struct Report {
    classification: Classification,
    level_reached: DiagnosticLevel,
    levels: Vec<LevelRecord>,
    degraded: Vec<String>,
    stacks: Option<crate::evidence::StackEvidence>,
    /// Whether L2 named a busy loop from stacks it sampled (not a reading it
    /// carried when it could not sample them).
    stack_busy_loop: bool,
    network: Option<crate::network::NetworkDiagnostics>,
    runtime: Vec<crate::runtime::RuntimeDiagnostic>,
}

impl Report {
    fn degrade(&mut self, reasons: impl IntoIterator<Item = String>) {
        for reason in reasons {
            if !self.degraded.contains(&reason) {
                self.degraded.push(reason);
            }
        }
    }

    fn record(
        &mut self,
        level: DiagnosticLevel,
        outcome: impl Into<String>,
        started: Instant,
        budget: Duration,
        ran: bool,
    ) {
        self.levels.push(LevelRecord {
            level,
            outcome: outcome.into(),
            category: ran.then_some(self.classification.category),
            confidence: ran.then_some(self.classification.confidence),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            budget_ms: u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
        });
    }

    fn absorb(&mut self, findings: LevelFindings, level: DiagnosticLevel) -> bool {
        if level == DiagnosticLevel::L2
            && findings.stacks.is_some()
            && findings
                .classification
                .as_ref()
                .is_some_and(|classification| classification.category == BlockedCategory::BusyLoop)
        {
            self.stack_busy_loop = true;
        }
        self.degrade(findings.degraded);
        if findings.stacks.is_some() {
            self.stacks = findings.stacks;
        }
        if findings.network.is_some() {
            self.network = findings.network;
        }
        if let Some(classification) = findings.classification {
            let prior = std::mem::replace(&mut self.classification, Classification::unknown());
            self.classification = merge_classifications(prior, classification, level);
        }
        self.level_reached = level;
        findings.active
    }
}

impl HangDiagnosticEngine {
    /// An engine over `backend`, with the default runtime probes.
    pub fn new(backend: Arc<dyn DiagnosticBackend>, config: EngineConfig) -> Self {
        // `[anti_halting] interactive_patterns` add to the built-in prompts.
        // One that is not a valid regular expression is skipped; the
        // configuration layer that reads them reports it
        // (`ah_command_trace_server::anti_halting::AntiHaltingSettings`).
        let mut prompts = InteractivePatternMatcher::new();
        prompts.add_patterns(config.interactive_patterns.iter().map(String::as_str));
        Self {
            backend,
            probes: Arc::new(RuntimeProbeRegistry::with_defaults()),
            config,
            prompts,
        }
    }

    /// The engine for the platform this process runs on.
    pub fn for_current_platform(config: EngineConfig) -> Self {
        #[cfg(target_os = "macos")]
        let backend: Arc<dyn DiagnosticBackend> = Arc::new(MacosBackend::new());
        #[cfg(target_os = "linux")]
        let backend: Arc<dyn DiagnosticBackend> = Arc::new(LinuxBackend::new());
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let backend: Arc<dyn DiagnosticBackend> = Arc::new(UnsupportedBackend {
            inspector: UnsupportedInspector,
            sampler: crate::progress::RealSampler::new(),
        });
        Self::new(backend, config)
    }

    /// Replace the runtime probes.
    #[must_use]
    pub fn with_probes(mut self, probes: RuntimeProbeRegistry) -> Self {
        self.probes = Arc::new(probes);
        self
    }

    /// The configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// The platform label of the backend.
    pub fn platform(&self) -> &'static str {
        self.backend.platform()
    }

    /// The backend's process inspector — what a caller monitoring the same
    /// processes uses to tell whether one is still running (and is still the
    /// process it was), with the platform support the engine has.
    pub fn inspector(&self) -> &dyn ah_proc_inspect::ProcessInspector {
        self.backend.inspector()
    }

    fn should_stop(
        &self,
        report: &Report,
        level: DiagnosticLevel,
        total: &DiagnosticBudget,
        cancel: &AtomicBool,
    ) -> Option<String> {
        self.should_stop_on(report, level, total, cancel, true)
    }

    /// [`Self::should_stop`], with `confident` deciding whether a confident
    /// classification is by itself a reason to stop.
    ///
    /// It is not after L0 of a **progress-aware** diagnosis. Progress is a
    /// rate, and L0 takes only the first of the two samples it needs, so a
    /// ladder that ends at L0 has never asked whether the command is
    /// working — and concludes a command that is, as stalled, on the
    /// strength of one momentary wait reading. (`sleep 600` on Linux reads
    /// as a confident `WaitingForEvent` at L0 from its `wchan` alone; so
    /// does any command between two pieces of work.) The second sample is
    /// L1's, which is why the engine's own table calls L1 the level "a
    /// progressing command ends at".
    fn should_stop_on(
        &self,
        report: &Report,
        level: DiagnosticLevel,
        total: &DiagnosticBudget,
        cancel: &AtomicBool,
        confident: bool,
    ) -> Option<String> {
        if cancel.load(Ordering::Relaxed) {
            return Some("cancelled".to_string());
        }
        if level.as_u8() >= self.config.max_level.as_u8() {
            return Some(format!(
                "configured maximum level is {}",
                self.config.max_level
            ));
        }
        // Confidence stops the ladder only about something it can name: a
        // confident `Unknown` is the state the next level exists to
        // resolve, not a reason to skip it.
        // A busy loop is concluded only on a stack that stays in one place
        // (`settle_busy_loop`), which only L2 shows: before L2 no confidence
        // in one stops the ladder.
        let awaits_stacks = report.classification.category == BlockedCategory::BusyLoop
            && level.as_u8() < DiagnosticLevel::L2.as_u8();
        if confident
            && !awaits_stacks
            && report.classification.category != BlockedCategory::Unknown
            && report.classification.confidence >= self.config.early_stop_confidence
        {
            return Some(format!(
                "{:.0}% confident at {level}",
                report.classification.confidence * 100.0
            ));
        }
        if total.is_expired() {
            return Some("the diagnosis budget is exhausted".to_string());
        }
        None
    }

    /// Run the ladder on `request.pid`. See the module documentation; call it
    /// from a thread that is not on the control path.
    ///
    /// # Errors
    ///
    /// [`DiagError::ProcessNotFound`] when the command's process does not
    /// exist (or exits during the diagnosis) — there is no stall to
    /// conclude. Other inspection failures degrade the evidence instead of
    /// failing the diagnosis.
    pub fn diagnose(
        &self,
        request: &DiagnosisRequest,
        observer: &dyn Fn(DiagnosisProgress),
        cancel: &AtomicBool,
    ) -> Result<DiagnosisOutcome, DiagError> {
        let started = Instant::now();
        let total = DiagnosticBudget::new(self.config.total_budget);
        let inspector = self.backend.inspector();
        let root_pid = request.pid;
        let root = inspector.get_process_info(root_pid).map_err(|error| match error {
            InspectError::ProcessExited(pid) => DiagError::ProcessNotFound(pid),
            other => DiagError::from(other),
        })?;

        let mut report = Report {
            classification: Classification::unknown(),
            level_reached: DiagnosticLevel::L0,
            levels: Vec::new(),
            degraded: Vec::new(),
            stacks: None,
            stack_busy_loop: false,
            network: None,
            runtime: Vec::new(),
        };
        report.degrade(self.backend.standing_limitations());
        let mut session = self.backend.session();
        let mut progress = TreeProgress::new(
            self.config.scoring.clone(),
            request.output_bytes.clone(),
            request.output_unknown.clone(),
        );
        let notify_start = |level| {
            observer(DiagnosisProgress::LevelStarted {
                pid: root_pid,
                level,
            })
        };
        let notify_done = |level, classification: &Classification| {
            observer(DiagnosisProgress::LevelCompleted {
                pid: root_pid,
                level,
                classification: classification.clone(),
            });
        };

        // ── L0: the tree, a quick look at each process, the focus ────────
        let level = DiagnosticLevel::L0;
        notify_start(level);
        let level_started = Instant::now();
        let budget = total.child(self.config.level_budget(level));
        let tree = match inspector.get_process_tree(root_pid) {
            Ok(tree) if !tree.is_empty() => tree,
            Ok(_) => vec![root.clone()],
            Err(error) => {
                report.degrade([format!("process tree unavailable: {error}")]);
                vec![root.clone()]
            }
        };
        let mut tree_pids: Vec<u32> = tree.iter().map(|process| process.pid).collect();
        progress.sample(self.backend.progress_sampler(), &tree_pids);

        let shapes = shape(&tree);
        let considered = shapes.len().min(self.config.max_tree_processes.max(1));
        let mut candidates = Vec::new();
        for (index, &(pid, depth, is_leaf)) in shapes.iter().take(considered).enumerate() {
            if index > 0 && budget.is_expired() {
                report.degrade([format!(
                    "L0 budget exhausted after {index} of {} processes of the tree",
                    shapes.len()
                )]);
                break;
            }
            match session.level0(pid, &budget) {
                Ok(findings) => {
                    report.degrade(findings.degraded);
                    if let Some(classification) = findings.classification {
                        candidates.push(Candidate {
                            pid,
                            depth,
                            is_leaf,
                            classification,
                        });
                    }
                }
                Err(DiagError::ProcessNotFound(_)) if pid != root_pid => {}
                Err(DiagError::ProcessNotFound(pid)) => {
                    return Err(DiagError::ProcessNotFound(pid));
                }
                Err(error) => report.degrade([format!("L0 could not inspect pid {pid}: {error}")]),
            }
        }
        if shapes.len() > considered {
            report.degrade([format!(
                "L0 considered {considered} of the tree's {} processes",
                shapes.len()
            )]);
        }
        let focus = select(&candidates).map_or(root_pid, |candidate| candidate.pid);
        if let Some(candidate) = candidates.iter().find(|candidate| candidate.pid == focus) {
            let mut classification = candidate.classification.clone();
            if focus != root_pid {
                classification.evidence.insert(
                    0,
                    format!("pid {focus} is where the command's tree is stuck (the command is pid {root_pid})"),
                );
            }
            report.classification = classification;
        }
        self.apply_output_patterns(&mut report, request, &progress);
        report.record(
            level,
            "completed",
            level_started,
            self.config.level_budget(level),
            true,
        );
        notify_done(level, &report.classification);

        let mut verdict = Verdict::Stalled;
        // What progress a level saw, when the request does not stop on it
        // (`DiagnosisRequest::full_ladder`): it decides the verdict once the
        // ladder has run. The latest level's reason is kept.
        let mut progress_seen: Option<String> = None;
        let mut stopped_by: Option<String> = self.should_stop_on(
            &report,
            level,
            &total,
            cancel,
            // See `should_stop_on`: a progress-aware diagnosis has taken
            // only its first progress sample here, so however sure L0 is of
            // what the command is waiting in, it cannot yet know whether
            // the command is waiting at all.
            !request.progress_aware,
        );

        // ── L1 ────────────────────────────────────────────────────────────
        let level = DiagnosticLevel::L1;
        if stopped_by.is_none() {
            notify_start(level);
            let level_started = Instant::now();
            let budget = total.child(self.config.level_budget(level));
            let mut focus_exited = false;
            let active = match session.level1(focus, &budget) {
                Ok(findings) => report.absorb(findings, level),
                Err(DiagError::ProcessNotFound(pid)) => {
                    self.focus_gone(&mut report, pid, root_pid, level)?;
                    focus_exited = true;
                    false
                }
                Err(error) => {
                    report.degrade([format!("L1 failed: {error}")]);
                    false
                }
            };
            // The sample progress is judged on must be far enough from L0's
            // for the command's work to have had a chance to show; see
            // `await_progress_window`.
            let window_cut_short = request.progress_aware
                && !focus_exited
                && self.await_progress_window(&mut report, &progress, &budget, cancel);
            self.refresh_tree_pids(root_pid, &mut tree_pids);
            progress.sample(self.backend.progress_sampler(), &tree_pids);
            self.apply_output_patterns(&mut report, request, &progress);
            report.record(
                level,
                "completed",
                level_started,
                self.config.level_budget(level),
                true,
            );
            notify_done(level, &report.classification);
            if request.progress_aware && (progress.is_progressing() || active) {
                let reason = if active {
                    "the process is executing with system calls (L1)".to_string()
                } else {
                    progress.describe()
                };
                stopped_by = Self::on_progress(request, reason, &mut verdict, &mut progress_seen);
            }
            if stopped_by.is_none() {
                stopped_by = if focus_exited {
                    Some(format!("pid {focus} exited"))
                } else {
                    // A window cut short has not asked the progress question
                    // properly, any more than L0 has: however sure L1 is of
                    // what the command waits in, the ladder goes on to L2,
                    // whose sample is taken over a longer span, rather than
                    // conclude a stall on a sliver.
                    self.should_stop_on(&report, level, &total, cancel, !window_cut_short)
                };
            }
        }
        self.record_skip(&mut report, level, &stopped_by);

        // ── L2 ────────────────────────────────────────────────────────────
        let level = DiagnosticLevel::L2;
        if stopped_by.is_none() {
            notify_start(level);
            let level_started = Instant::now();
            let budget = total.child(self.config.level_budget(level));
            let plan = StackPlan {
                samples: self.config.stack_samples,
                interval: self.config.stack_sample_interval(),
                stable_samples: self.config.stable_stack_samples,
            };
            let mut focus_exited = false;
            let active = match session.level2(focus, &plan, &budget, cancel) {
                Ok(findings) => report.absorb(findings, level),
                Err(DiagError::ProcessNotFound(pid)) => {
                    self.focus_gone(&mut report, pid, root_pid, level)?;
                    focus_exited = true;
                    false
                }
                Err(error) => {
                    report.degrade([format!("L2 failed: {error}")]);
                    false
                }
            };
            if self.config.capture_runtime_dumps {
                self.run_probes(&mut report, &tree, &budget);
            }
            self.refresh_tree_pids(root_pid, &mut tree_pids);
            progress.sample(self.backend.progress_sampler(), &tree_pids);
            self.apply_output_patterns(&mut report, request, &progress);
            // Settled before the level reports and before the stop decision,
            // so that a reading set aside neither shows as L2's nor ends the
            // ladder before L3.
            settle_busy_loop(&mut report, &progress);
            report.record(
                level,
                "completed",
                level_started,
                self.config.level_budget(level),
                true,
            );
            notify_done(level, &report.classification);
            if request.progress_aware && (active || progress.is_progressing()) {
                let reason = if active {
                    "the process is executing varying code (L2 stacks)".to_string()
                } else {
                    progress.describe()
                };
                stopped_by = Self::on_progress(request, reason, &mut verdict, &mut progress_seen);
            }
            if stopped_by.is_none() {
                stopped_by = if focus_exited {
                    Some(format!("pid {focus} exited"))
                } else {
                    self.should_stop(&report, level, &total, cancel)
                };
            }
        }
        self.record_skip(&mut report, level, &stopped_by);
        // A ladder that stopped before L2 (its budget, its maximum level, a
        // command that exited) never sampled the stacks.
        settle_busy_loop(&mut report, &progress);

        // ── L3 ────────────────────────────────────────────────────────────
        let level = DiagnosticLevel::L3;
        let network_relevant = matches!(
            report.classification.category,
            BlockedCategory::Network | BlockedCategory::Unknown | BlockedCategory::WaitingForEvent
        );
        if stopped_by.is_none() && !self.config.capture_network {
            stopped_by = Some("network capture is disabled".to_string());
        } else if stopped_by.is_none() && !network_relevant {
            stopped_by = Some(format!(
                "not a network question ({})",
                report.classification.category.code()
            ));
        }
        if stopped_by.is_none() {
            notify_start(level);
            let level_started = Instant::now();
            let budget = total.child(self.config.level_budget(level));
            match session.level3(focus, &budget) {
                Ok(findings) => {
                    report.absorb(findings, level);
                }
                Err(DiagError::ProcessNotFound(pid)) => {
                    self.focus_gone(&mut report, pid, root_pid, level)?
                }
                Err(error) => report.degrade([format!("L3 failed: {error}")]),
            }
            report.record(
                level,
                "completed",
                level_started,
                self.config.level_budget(level),
                true,
            );
            notify_done(level, &report.classification);
        }
        self.record_skip(&mut report, level, &stopped_by);

        // A full ladder that saw the command progress anywhere on it is not
        // a stall (`AAH-AREQ3`): the classification is the bundle's, the
        // verdict is progress's.
        if let Some(reason) = progress_seen {
            verdict = Verdict::Progressing { reason };
        }

        if total.is_expired()
            && report.level_reached.as_u8() < self.config.max_level.as_u8()
            && verdict == Verdict::Stalled
            && report.classification.confidence < self.config.early_stop_confidence
        {
            report.degrade([format!(
                "the {} ms diagnosis budget ran out at {}",
                self.config.total_budget.as_millis(),
                report.level_reached
            )]);
        }

        let bundle = self.assemble(request, &root, &tree, focus, &progress, report);
        Ok(DiagnosisOutcome {
            verdict,
            bundle,
            elapsed: started.elapsed(),
        })
    }

    /// Act on progress a level saw, for `reason`: a request that stops on
    /// progress gets [`Verdict::Progressing`] now and the reason the ladder
    /// stops (returned); a full-ladder request
    /// ([`DiagnosisRequest::full_ladder`]) has it noted in `progress_seen`,
    /// for the verdict once the ladder has run, and the ladder goes on.
    fn on_progress(
        request: &DiagnosisRequest,
        reason: String,
        verdict: &mut Verdict,
        progress_seen: &mut Option<String>,
    ) -> Option<String> {
        if request.stops_on_progress() {
            *verdict = Verdict::Progressing { reason };
            Some("the command is making progress".to_string())
        } else {
            *progress_seen = Some(reason);
            None
        }
    }

    /// Wait until `config.progress_window` has passed since the first
    /// progress sample, within `budget` and until `cancel` is set.
    ///
    /// Progress is a rate, and the verdict compares two samples: when they
    /// are closer together than the gap between two pieces of the command's
    /// work, the command shows no growth however hard it is working. The
    /// levels between the samples took a few milliseconds on Linux (L1 is a
    /// single `/proc` read), so a command writing every 50 ms was judged
    /// stalled most of the time; macOS's L1 already spans 400 ms between its
    /// snapshots and waits here for nothing. When the budget cannot fit the
    /// window the bundle says how short the observation was, since a stall
    /// verdict on it is weaker than one on the full window, and the result
    /// is `true` so that the caller does not stop the ladder on it.
    fn await_progress_window(
        &self,
        report: &mut Report,
        progress: &TreeProgress,
        budget: &DiagnosticBudget,
        cancel: &AtomicBool,
    ) -> bool {
        /// How often the wait looks at the cancel flag, so a command that
        /// stops is not held up by a diagnosis that no longer matters.
        const CANCEL_POLL: Duration = Duration::from_millis(20);
        let Some(observed) = progress.observed_for() else {
            return false;
        };
        let wanted = self.config.progress_window.saturating_sub(observed);
        let wait = wanted.min(budget.remaining_or_zero());
        let until = Instant::now() + wait;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let now = Instant::now();
            if now >= until {
                break;
            }
            std::thread::sleep((until - now).min(CANCEL_POLL));
        }
        if wait < wanted {
            report.degrade([format!(
                "progress observed over {} ms, short of the {} ms window (L1 budget)",
                progress.observed_for().unwrap_or_default().as_millis(),
                self.config.progress_window.as_millis()
            )]);
            return true;
        }
        false
    }

    /// The focus process exited mid-diagnosis: fatal only when it was the
    /// command itself.
    fn focus_gone(
        &self,
        report: &mut Report,
        pid: u32,
        root_pid: u32,
        level: DiagnosticLevel,
    ) -> Result<(), DiagError> {
        if pid == root_pid || !self.backend_has(root_pid) {
            return Err(DiagError::ProcessNotFound(root_pid));
        }
        report.degrade([format!(
            "pid {pid} exited during {level}; the diagnosis stops at the evidence gathered so far"
        )]);
        Ok(())
    }

    /// Re-read the command's process tree before a progress sample.
    ///
    /// Progress is what the whole tree does, and the tree changes during a
    /// diagnosis: a build runs one short-lived compiler per file, so the
    /// children L0 saw may all be gone by L1 while their successors do the
    /// work. Sampling only L0's pids would see none of it and conclude a
    /// working build stalled. A tree that cannot be read keeps the previous
    /// list (`TreeProgress` skips pids that are gone).
    fn refresh_tree_pids(&self, root_pid: u32, pids: &mut Vec<u32>) {
        if let Ok(tree) = self.backend.inspector().get_process_tree(root_pid) {
            if !tree.is_empty() {
                *pids = tree.iter().map(|process| process.pid).collect();
            }
        }
    }

    fn backend_has(&self, pid: u32) -> bool {
        self.backend.inspector().get_process_info(pid).is_ok()
    }

    /// Record a level that did not run.
    fn record_skip(
        &self,
        report: &mut Report,
        level: DiagnosticLevel,
        stopped_by: &Option<String>,
    ) {
        let ran = report.levels.iter().any(|record| record.level == level);
        if ran {
            return;
        }
        if let Some(reason) = stopped_by {
            report.levels.push(LevelRecord {
                level,
                outcome: format!("skipped: {reason}"),
                category: None,
                confidence: None,
                elapsed_ms: 0,
                budget_ms: u64::try_from(self.config.level_budget(level).as_millis())
                    .unwrap_or(u64::MAX),
            });
        }
    }

    /// A prompt in the command's last output corroborates an interactive
    /// reading — only while that output is known: once a process of the tree
    /// stopped reporting, what it printed last may not be the last output.
    /// Known means known throughout the diagnosis: the request's output was
    /// taken at its start, before a state that ended since.
    fn apply_output_patterns(
        &self,
        report: &mut Report,
        request: &DiagnosisRequest,
        progress: &TreeProgress,
    ) {
        if report.classification.category != BlockedCategory::Interactive
            || request.output_is_unknown()
            || progress.output_unknown_seen()
        {
            return;
        }
        let Some(output) = request.recent_output.as_deref() else {
            return;
        };
        let tail: Vec<&str> = output.lines().rev().take(5).collect();
        let Some(line) = tail.iter().find(|line| self.prompts.matches(line)) else {
            return;
        };
        let note = format!("the last output looks like a prompt: {:?}", line.trim());
        if report.classification.evidence.contains(&note) {
            return;
        }
        report.classification.evidence.push(note);
        report.classification.confidence = (report.classification.confidence + 0.05).min(0.99);
    }

    /// Run every applicable, non-destructive runtime probe within the rest of
    /// the L2 budget.
    fn run_probes(&self, report: &mut Report, tree: &[ProcessInfo], budget: &DiagnosticBudget) {
        for process in tree {
            for probe in self.probes.safe_probes_for(process) {
                let remaining = budget.remaining_or_zero().min(MAX_PROBE_TIME);
                if remaining.is_zero() {
                    report.degrade([format!(
                        "runtime probe {} for pid {} skipped: L2 budget exhausted",
                        probe.name(),
                        process.pid
                    )]);
                    continue;
                }
                match probe.capture(process.pid, remaining) {
                    Ok(diagnostic) => report.runtime.push(diagnostic),
                    Err(error) => report.degrade([format!(
                        "runtime probe {} for pid {} failed: {error}",
                        probe.name(),
                        process.pid
                    )]),
                }
            }
        }
    }

    fn assemble(
        &self,
        request: &DiagnosisRequest,
        root: &ProcessInfo,
        tree: &[ProcessInfo],
        focus: u32,
        progress: &TreeProgress,
        report: Report,
    ) -> HangEvidenceBundle {
        let category = report.classification.category;
        let mut bundle = HangEvidenceBundle::new(root.pid, report.classification)
            .with_diagnostic_level(report.level_reached)
            .with_actions(get_remediation_actions(category));
        if let Some(command) = &request.command {
            bundle = bundle.with_command(command.clone());
        }
        if let Some(output) = request.recent_output.as_deref().filter(|output| !output.is_empty()) {
            bundle = bundle.with_output(OutputSample::from_output(
                output,
                OUTPUT_HEAD_LINES,
                OUTPUT_TAIL_LINES,
            ));
        }
        bundle.platform = Some(self.backend.platform().to_string());
        bundle.focus_pid = (focus != root.pid).then_some(focus);
        bundle.process_tree = tree.iter().take(MAX_BUNDLE_PROCESSES).cloned().collect();
        if self.config.capture_open_fds {
            match self.backend.inspector().enumerate_fds(focus) {
                Ok(fds) => {
                    bundle.descriptors = fds.into_iter().take(MAX_BUNDLE_DESCRIPTORS).collect()
                }
                Err(error) => {
                    bundle =
                        bundle.with_degradation(format!("descriptor list unavailable: {error}"));
                }
            }
        }
        bundle.network = report.network;
        bundle.stacks = report.stacks;
        bundle.runtime_diagnostics = report.runtime;
        // One answer for the evidence and the degradation: the output was
        // unknown for this diagnosis if it was at any sample, or is now (the
        // state may begin or end while the ladder runs).
        let output_unknown = progress.output_unknown_seen() || request.output_is_unknown();
        bundle.progress = progress.evidence().map(|mut evidence| {
            evidence.output_unknown |= output_unknown;
            evidence
        });
        if output_unknown {
            bundle = bundle.with_degradation(
                "output unknown: a process of the command's tree stopped reporting while it goes \
                 on (it installed a seccomp filter); its output is not counted, and the output \
                 sample may not be the last thing the command printed"
                    .to_string(),
            );
        }
        bundle.levels = report.levels;
        for reason in report.degraded {
            bundle = bundle.with_degradation(reason);
        }
        bundle
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    #[test]
    fn agreement_keeps_the_higher_confidence_and_all_evidence() {
        let merged = merge_classifications(
            Classification::new(BlockedCategory::Interactive, 0.6).with_evidence("tty stdin"),
            Classification::new(BlockedCategory::Interactive, 0.9).with_evidence("read() frame"),
            DiagnosticLevel::L2,
        );
        assert_eq!(merged.category, BlockedCategory::Interactive);
        assert!((merged.confidence - 0.9).abs() < f32::EPSILON);
        assert_eq!(
            merged.evidence,
            vec!["tty stdin".to_string(), "read() frame".to_string()]
        );
    }

    #[test]
    fn a_weaker_disagreement_does_not_change_the_reading() {
        let merged = merge_classifications(
            Classification::new(BlockedCategory::Network, 0.9),
            Classification::new(BlockedCategory::WaitingForEvent, 0.5),
            DiagnosticLevel::L3,
        );
        assert_eq!(merged.category, BlockedCategory::Network);
        assert!(merged.evidence.iter().any(|line| line.contains("POLL")));
    }

    /// A later level that names nothing never overrides one that did,
    /// however sure of its nothing it is.
    #[test]
    fn a_confident_unknown_does_not_supersede_a_real_reading() {
        let merged = merge_classifications(
            Classification::new(BlockedCategory::BusyLoop, 0.5).with_evidence("L0: 99% CPU"),
            Classification::new(BlockedCategory::Unknown, 1.0),
            DiagnosticLevel::L1,
        );
        assert_eq!(merged.category, BlockedCategory::BusyLoop);
        assert!((merged.confidence - 0.5).abs() < f32::EPSILON);
        assert!(
            merged.evidence.iter().any(|line| line.contains("the earlier reading stands")),
            "{:?}",
            merged.evidence
        );
    }

    /// And the other direction: a level that **names** the category wins
    /// over an earlier `Unknown` however sure that `Unknown` was.
    ///
    /// Guarding only the first direction leaves the defect one step
    /// further along — with the early stop no longer tripping on
    /// `Unknown`, every later level gets to run, names the category, and
    /// is demoted to an evidence line under a conclusion that still says
    /// `Unknown`.
    #[test]
    fn a_named_reading_supersedes_an_earlier_unknown_however_confident() {
        let merged = merge_classifications(
            Classification::new(BlockedCategory::Unknown, 0.99)
                .with_evidence("L0: in no syscall at all"),
            Classification::new(BlockedCategory::Network, 0.6),
            DiagnosticLevel::L1,
        );
        assert_eq!(merged.category, BlockedCategory::Network);
        assert!((merged.confidence - 0.6).abs() < f32::EPSILON, "{merged:?}");
        assert!(
            merged.evidence.iter().any(|line| line.contains("in no syscall at all")),
            "the superseded reading's evidence is kept: {:?}",
            merged.evidence
        );
    }

    /// But a level that can only say `Unknown` still records its
    /// confidence when there was nothing to keep.
    #[test]
    fn an_unknown_over_an_unknown_is_still_a_merge() {
        let merged = merge_classifications(
            Classification::new(BlockedCategory::Unknown, 0.2),
            Classification::new(BlockedCategory::Unknown, 0.7),
            DiagnosticLevel::L1,
        );
        assert_eq!(merged.category, BlockedCategory::Unknown);
        assert!((merged.confidence - 0.7).abs() < f32::EPSILON);
    }

    #[test]
    fn a_stronger_disagreement_supersedes_and_says_so() {
        let merged = merge_classifications(
            Classification::new(BlockedCategory::Unknown, 0.3),
            Classification::new(BlockedCategory::BusyLoop, 0.95),
            DiagnosticLevel::L2,
        );
        assert_eq!(merged.category, BlockedCategory::BusyLoop);
        assert!(merged.evidence.iter().any(|line| line.contains("superseded")));
    }
}
