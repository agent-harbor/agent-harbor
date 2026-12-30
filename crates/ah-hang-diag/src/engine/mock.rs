// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A scripted [`DiagnosticBackend`] for exercising the ladder itself —
//! escalation order, early stopping, budget enforcement, focus selection,
//! progress verdicts and degraded marking — deterministically, without real
//! stuck processes (the platform backends are tested against the fixture
//! binaries instead).
//!
//! Each `(pid, level)` can be scripted with findings (or an error) and a
//! delay; every level invocation is recorded so a test can assert which
//! levels ran, in what order, and for which process.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ah_proc_inspect::{MockProcessInspector, ProcessInfo, ProcessInspector};

use super::backend::{DiagnosticBackend, LevelFindings, LevelSession, StackPlan};
use crate::budget::DiagnosticBudget;
use crate::error::DiagError;
use crate::evidence::DiagnosticLevel;
use crate::progress::{MockSampler, ProgressSample, ProgressSampler};

/// One scripted level result.
#[derive(Debug, Clone)]
struct Scripted {
    result: Result<LevelFindings, DiagError>,
    delay: Duration,
    /// Whether the delay honours the level budget (stops when it expires),
    /// like a well-behaved platform level does.
    respect_budget: bool,
}

#[derive(Debug, Default)]
struct Script {
    levels: HashMap<(u32, u8), Scripted>,
    calls: Vec<(u32, DiagnosticLevel)>,
    budgets: Vec<(u32, DiagnosticLevel, Duration)>,
    /// Flags raised when a level of a process runs.
    raises: Vec<(u32, DiagnosticLevel, Arc<AtomicBool>)>,
}

fn lock(script: &Mutex<Script>) -> MutexGuard<'_, Script> {
    script.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The scripted backend. See the module documentation.
pub struct MockBackend {
    inspector: MockProcessInspector,
    sampler: Box<dyn ProgressSampler>,
    script: Arc<Mutex<Script>>,
    limitations: Vec<String>,
}

impl std::fmt::Debug for MockBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockBackend").field("limitations", &self.limitations).finish()
    }
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBackend {
    /// A backend with no processes, a progress sampler reporting no
    /// activity, and no scripted levels (every level finds nothing).
    pub fn new() -> Self {
        Self {
            inspector: MockProcessInspector::new(),
            sampler: Box::new(MockSampler::constant(ProgressSample::new())),
            script: Arc::new(Mutex::new(Script::default())),
            limitations: Vec::new(),
        }
    }

    /// Add a process (the tree is derived from parent pids).
    #[must_use]
    pub fn with_process(mut self, pid: u32, ppid: u32, name: &str) -> Self {
        let mut info = ProcessInfo::new(pid);
        info.ppid = ppid;
        info.cmdline = vec![name.to_string()];
        self.inspector.add_process(info);
        self
    }

    /// Add a process with its executable and argument vector (what an
    /// inspection of it reads back).
    #[must_use]
    pub fn with_process_command(mut self, pid: u32, ppid: u32, exe: &str, argv: &[&str]) -> Self {
        let mut info = ProcessInfo::new(pid);
        info.ppid = ppid;
        info.exe = std::path::PathBuf::from(exe);
        info.cmdline = argv.iter().map(|arg| (*arg).to_string()).collect();
        self.inspector.add_process(info);
        self
    }

    /// Give `pid` the open descriptors `fds` (what an enumeration of them
    /// reads back).
    #[must_use]
    pub fn with_fds(mut self, pid: u32, fds: Vec<ah_proc_inspect::FdInfo>) -> Self {
        self.inspector.set_fds(pid, fds);
        self
    }

    /// Make every inspection of `pid` fail with `error` (a process the
    /// platform refuses to describe).
    #[must_use]
    pub fn with_process_error(mut self, pid: u32, error: ah_proc_inspect::InspectError) -> Self {
        self.inspector.set_error(pid, error);
        self
    }

    /// Replace the progress sampler.
    #[must_use]
    pub fn with_progress_sampler(mut self, sampler: impl ProgressSampler + 'static) -> Self {
        self.sampler = Box::new(sampler);
        self
    }

    /// Add a standing platform limitation.
    #[must_use]
    pub fn with_limitation(mut self, limitation: impl Into<String>) -> Self {
        self.limitations.push(limitation.into());
        self
    }

    /// Script `level` of `pid` to return `findings` after `delay`.
    #[must_use]
    pub fn with_level(
        self,
        pid: u32,
        level: DiagnosticLevel,
        findings: LevelFindings,
        delay: Duration,
    ) -> Self {
        lock(&self.script).levels.insert(
            (pid, level.as_u8()),
            Scripted {
                result: Ok(findings),
                delay,
                respect_budget: true,
            },
        );
        self
    }

    /// Script `level` of `pid` to block for `delay` regardless of its budget
    /// — a misbehaving platform level — and then return `findings`.
    #[must_use]
    pub fn with_overrunning_level(
        self,
        pid: u32,
        level: DiagnosticLevel,
        findings: LevelFindings,
        delay: Duration,
    ) -> Self {
        lock(&self.script).levels.insert(
            (pid, level.as_u8()),
            Scripted {
                result: Ok(findings),
                delay,
                respect_budget: false,
            },
        );
        self
    }

    /// Script `level` of `pid` to fail with `error`.
    #[must_use]
    pub fn with_level_error(self, pid: u32, level: DiagnosticLevel, error: DiagError) -> Self {
        lock(&self.script).levels.insert(
            (pid, level.as_u8()),
            Scripted {
                result: Err(error),
                delay: Duration::ZERO,
                respect_budget: true,
            },
        );
        self
    }

    /// Raise `flag` when `level` of `pid` runs: something changes while the
    /// ladder is between two progress samples.
    #[must_use]
    pub fn with_flag_raised_at(
        self,
        pid: u32,
        level: DiagnosticLevel,
        flag: Arc<AtomicBool>,
    ) -> Self {
        lock(&self.script).raises.push((pid, level, flag));
        self
    }

    /// Every level invocation so far, in order.
    pub fn calls(&self) -> Vec<(u32, DiagnosticLevel)> {
        lock(&self.script).calls.clone()
    }

    /// The budget each level invocation was given.
    pub fn budgets(&self) -> Vec<(u32, DiagnosticLevel, Duration)> {
        lock(&self.script).budgets.clone()
    }
}

impl DiagnosticBackend for MockBackend {
    fn platform(&self) -> &'static str {
        "mock"
    }

    fn inspector(&self) -> &dyn ProcessInspector {
        &self.inspector
    }

    fn progress_sampler(&self) -> &dyn ProgressSampler {
        self.sampler.as_ref()
    }

    fn session(&self) -> Box<dyn LevelSession> {
        Box::new(MockSession {
            script: Arc::clone(&self.script),
        })
    }

    fn standing_limitations(&self) -> Vec<String> {
        self.limitations.clone()
    }
}

struct MockSession {
    script: Arc<Mutex<Script>>,
}

impl MockSession {
    fn run(
        &self,
        pid: u32,
        level: DiagnosticLevel,
        budget: &DiagnosticBudget,
        cancel: Option<&AtomicBool>,
    ) -> Result<LevelFindings, DiagError> {
        let scripted = {
            let mut script = lock(&self.script);
            script.calls.push((pid, level));
            script.budgets.push((pid, level, budget.remaining_or_zero()));
            for (at_pid, at_level, flag) in &script.raises {
                if (*at_pid, *at_level) == (pid, level) {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            script.levels.get(&(pid, level.as_u8())).cloned()
        };
        let Some(scripted) = scripted else {
            return Ok(LevelFindings::default());
        };
        let until = Instant::now() + scripted.delay;
        while Instant::now() < until {
            if scripted.respect_budget
                && (budget.is_expired() || cancel.is_some_and(|c| c.load(Ordering::Relaxed)))
            {
                return Ok(LevelFindings::degraded(format!(
                    "{level}: budget exhausted (mock)"
                )));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        scripted.result
    }
}

impl LevelSession for MockSession {
    fn level0(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        self.run(pid, DiagnosticLevel::L0, budget, None)
    }

    fn level1(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        self.run(pid, DiagnosticLevel::L1, budget, None)
    }

    fn level2(
        &mut self,
        pid: u32,
        _plan: &StackPlan,
        budget: &DiagnosticBudget,
        cancel: &AtomicBool,
    ) -> Result<LevelFindings, DiagError> {
        self.run(pid, DiagnosticLevel::L2, budget, Some(cancel))
    }

    fn level3(&mut self, pid: u32, budget: &DiagnosticBudget) -> Result<LevelFindings, DiagError> {
        self.run(pid, DiagnosticLevel::L3, budget, None)
    }
}
