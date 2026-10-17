// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS stack sampling for L2 diagnosis (anti-halting status M16, degraded).
//!
//! macOS has no unentitled equivalent of Linux's `/proc/<pid>/task/*/stack`
//! or `perf_event_open`: reading another process's registers and stack needs
//! its task port, which only root or a binary carrying the debugger
//! entitlement may obtain ([`entitlement`]). Without it
//! (`specs/Agent-Anti-Halting.md` § "macOS Degraded Mode"), L2 falls back to
//! the system's `sample(1)` tool ([`sample_tool`]), which is allowed to
//! sample non-hardened processes of the same user. Results gathered that way
//! are always marked degraded: they are symbol-level user stacks from an
//! external tool, with no registers and no kernel frames.
//!
//! [`MacosStackSampler`] ties the two together and converts a `sample`
//! report into the crate's [`StackSample`]/[`StackWindow`] vocabulary so the
//! shared similarity and classification logic ([`crate::stack`]) applies.
//! Frames are compared **by function** (`module!symbol`), because `sample`
//! already collapses the instruction offsets of one function into one node;
//! comparing by instruction address would make a tight loop look like
//! varying stacks.

pub mod entitlement;
pub mod sample_tool;

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{StackFrame, StackSample, StackWindow};
pub use entitlement::task_port_available;
pub use sample_tool::{
    MIN_SAMPLE_DURATION, SAMPLE_TOOL_OVERHEAD, SAMPLE_TOOL_PATH, SampleReport, SampleTool,
    SampleToolError, SampledFrame, SampledPath, SampledThread, parse_sample_report,
};

/// The shortest L2 budget in which a `sample` run can complete.
pub const MIN_L2_BUDGET: Duration = Duration::from_millis(
    MIN_SAMPLE_DURATION.as_millis() as u64 + SAMPLE_TOOL_OVERHEAD.as_millis() as u64,
);

/// A stack observation of one process.
#[derive(Debug, Clone)]
pub struct MacosStackObservation {
    /// Every thread's sampled stacks.
    pub report: SampleReport,
    /// Whether this process could have read the target's task port.
    pub entitled: bool,
    /// Why the observation is degraded (always set on the `sample` path).
    pub degraded_reason: String,
}

/// macOS L2 stack sampler. See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct MacosStackSampler {
    tool: SampleTool,
}

impl MacosStackSampler {
    /// A sampler using `/usr/bin/sample`.
    pub fn new() -> Self {
        Self::default()
    }

    /// A sampler using a specific `sample` binary (tests use a missing path
    /// to exercise the unavailable case).
    pub fn with_tool(tool: SampleTool) -> Self {
        Self { tool }
    }

    /// Whether the `sample` tool is installed.
    pub fn tool_available(&self) -> bool {
        self.tool.is_available()
    }

    /// Sample every thread of `pid` at `interval` within `budget`.
    ///
    /// # Errors
    ///
    /// The [`SampleToolError`] when no report could be obtained; the caller
    /// records it as the reason L2 is degraded and carries on with L1's
    /// classification.
    pub fn sample(
        &self,
        pid: u32,
        interval: Duration,
        budget: Duration,
        cancel: &AtomicBool,
    ) -> Result<MacosStackObservation, SampleToolError> {
        let entitled = task_port_available(pid);
        let report = self.tool.sample(pid, interval, budget, cancel)?;
        let degraded_reason = if entitled {
            "macOS L2: stacks from the external sample(1) tool (register-level unwinding through \
             the task port is not implemented)"
                .to_string()
        } else {
            "macOS L2: no task port without the debugger entitlement; stacks from the external \
             sample(1) tool (user frames only, no registers or kernel frames)"
                .to_string()
        };
        Ok(MacosStackObservation {
            report,
            entitled,
            degraded_reason,
        })
    }
}

/// FNV-1a: a stable identity for a function across samples and runs.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A sampled frame as a [`StackFrame`] whose address is the function's
/// identity (see the module documentation for why).
pub fn function_frame(frame: &SampledFrame) -> StackFrame {
    let identity = frame.display();
    let mut built = StackFrame::with_symbol(fnv1a(identity.as_bytes()), frame.symbol.clone());
    built.module = frame.module.clone();
    built
}

/// One [`StackSample`] per sampled stack of `thread`, repeated in proportion
/// to how often it was observed, as a window of at most `max_samples` — the
/// shape [`crate::stack::classify_from_window`] expects.
pub fn thread_window(thread: &SampledThread, max_samples: usize) -> StackWindow {
    let capacity = max_samples.max(1);
    let mut window = StackWindow::new(capacity);
    let total = thread.samples.max(1) as f32;
    let thread_id = u32::try_from(thread.thread_id).unwrap_or(thread.thread_id as u32);
    for path in &thread.paths {
        let share = path.samples as f32 / total;
        let copies = ((share * capacity as f32).round() as usize).max(usize::from(share >= 0.05));
        if copies == 0 {
            continue;
        }
        let frames: Vec<StackFrame> = path.frames.iter().map(function_frame).collect();
        for _ in 0..copies {
            window.push(StackSample::new(thread_id, frames.clone()));
        }
    }
    window
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(symbols: &[&str], samples: u32) -> SampledPath {
        SampledPath {
            frames: symbols
                .iter()
                .map(|symbol| SampledFrame {
                    symbol: (*symbol).to_string(),
                    module: Some("fixture".to_string()),
                })
                .collect(),
            samples,
        }
    }

    #[test]
    fn a_single_stack_is_a_fully_similar_window() {
        let thread = SampledThread {
            thread_id: 7,
            label: None,
            samples: 83,
            paths: vec![path(&["black_box", "main", "start"], 83)],
        };
        let window = thread_window(&thread, 10);
        assert_eq!(window.len(), 10);
        assert!((window.average_similarity() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn many_different_stacks_are_a_dissimilar_window() {
        let thread = SampledThread {
            thread_id: 7,
            label: None,
            samples: 100,
            paths: (0..10)
                .map(|i| {
                    let leaf = format!("work_{i}");
                    let caller = format!("stage_{i}");
                    SampledPath {
                        frames: vec![
                            SampledFrame {
                                symbol: leaf,
                                module: None,
                            },
                            SampledFrame {
                                symbol: caller,
                                module: None,
                            },
                            SampledFrame {
                                symbol: "main".into(),
                                module: None,
                            },
                        ],
                        samples: 10,
                    }
                })
                .collect(),
        };
        let window = thread_window(&thread, 10);
        assert!(
            window.average_similarity() < 0.5,
            "{}",
            window.average_similarity()
        );
    }

    /// Stacks gathered through the `sample(1)` fallback are always marked
    /// degraded, and say why.
    #[test]
    fn test_degraded_flag() {
        let mut child =
            std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep");
        let observation = MacosStackSampler::new().sample(
            child.id(),
            Duration::from_millis(10),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        );
        let _ = child.kill();
        let _ = child.wait();
        let observation = observation.expect("sample a same-user process");
        assert!(!observation.entitled);
        assert!(
            observation.degraded_reason.contains("sample(1)")
                && observation.degraded_reason.contains("debugger entitlement"),
            "{}",
            observation.degraded_reason
        );
        assert!(!observation.report.threads.is_empty());
    }

    #[test]
    fn frames_compare_by_function_not_by_offset() {
        let a = function_frame(&SampledFrame {
            symbol: "spin".into(),
            module: Some("bin".into()),
        });
        let b = function_frame(&SampledFrame {
            symbol: "spin".into(),
            module: Some("bin".into()),
        });
        assert_eq!(a.address, b.address);
        let c = function_frame(&SampledFrame {
            symbol: "spin".into(),
            module: Some("other".into()),
        });
        assert_ne!(a.address, c.address);
    }
}
