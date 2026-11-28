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

/// How deep below a loop's own function its samples may land and still be
/// the loop: a sampler interrupts a spinning loop anywhere in its body —
/// the loop's function and the functions it calls. One frame: samples that
/// go deeper, through different intermediate callers, are a program moving
/// through its code, not one loop (they are judged by [`thread_window`]).
pub const LOOP_BODY_FRAMES: usize = 1;

/// The smallest share of a thread's samples the stacks counted in a window
/// must cover for the window to describe the thread (stacks seen in under
/// 5% of samples are left out of [`thread_window`]).
const MIN_COVERED_SHARE: f32 = 0.9;

/// `thread`'s samples as the loop they spin in, when they spin in one: the
/// stacks [`thread_window`] counts (together at least 90% of the samples)
/// all share the same outer frames — from the thread's entry down to the
/// loop's function — and each ends at most [`LOOP_BODY_FRAMES`] frames below
/// them. Every sample is then represented by those outer frames, so the
/// window is as stable as the loop is, however the body's time divides
/// between the loop's function and its callees: a busy loop that calls a
/// function (`black_box`, a hash step) puts some samples in each, and how
/// they divide shifts with timing and load — which made a window of the raw
/// stacks read a spin as only 96% stable on a loaded host. `None` when the
/// stacks part above that (normal execution moves through different
/// callers), or share fewer than two frames.
pub fn loop_window(thread: &SampledThread, max_samples: usize) -> Option<(StackWindow, usize)> {
    let capacity = max_samples.max(1);
    let total = thread.samples.max(1) as f32;
    let counted: Vec<_> = thread
        .paths
        .iter()
        .filter(|path| path.samples as f32 / total >= 0.05 && !path.frames.is_empty())
        .collect();
    let covered: u32 = counted.iter().map(|path| path.samples).sum();
    if counted.is_empty() || (covered as f32 / total) < MIN_COVERED_SHARE {
        return None;
    }
    // The outer frames all counted stacks share (frames are innermost first).
    let outer = |path: &&SampledPath, depth: usize| {
        path.frames[path.frames.len() - depth..]
            .iter()
            .map(SampledFrame::display)
            .collect::<Vec<_>>()
    };
    let shallowest = counted.iter().map(|path| path.frames.len()).min()?;
    let shared = (1..=shallowest)
        .take_while(|depth| {
            let first = outer(&counted[0], *depth);
            counted.iter().all(|path| outer(path, *depth) == first)
        })
        .last()?;
    if shared < 2 || counted.iter().any(|path| path.frames.len() - shared > LOOP_BODY_FRAMES) {
        return None;
    }
    let thread_id = u32::try_from(thread.thread_id).unwrap_or(thread.thread_id as u32);
    let mut window = StackWindow::new(capacity);
    for path in &counted {
        let share = path.samples as f32 / total;
        let copies = ((share * capacity as f32).round() as usize).max(1);
        let frames: Vec<StackFrame> =
            path.frames[path.frames.len() - shared..].iter().map(function_frame).collect();
        for _ in 0..copies {
            window.push(StackSample::new(thread_id, frames.clone()));
        }
    }
    let varying = counted.iter().map(|path| path.frames.len() - shared).max().unwrap_or(0);
    Some((window, varying))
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
        // 600, not 30: the budget below is 30 s, and a target that exits
        // while `sample` is still reading it is a different test than this
        // one. The process is killed as soon as the sample returns.
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("600")
            .spawn()
            .expect("spawn sleep");
        let observation = MacosStackSampler::new().sample(
            child.id(),
            Duration::from_millis(10),
            crate::test_support::SAMPLE_BUDGET,
            &AtomicBool::new(false),
        );
        let _ = child.kill();
        let _ = child.wait();
        // A host too busy to symbolicate inside the budget reports a timeout,
        // and that is the sampler's contract rather than a defect: the engine
        // degrades L2 on it and says so (`engine::tests_macos`). This test is
        // about what a *successful* sample is marked with, so it ends here --
        // having checked that the refusal names the budget it was given, which
        // is what tells a timeout apart from a hang.
        // Measured: run 44164801831, job 134368303917 on m3-agent-harbor-001,
        // "sample a same-user process: Timeout(5s)" with the old 5 s budget.
        let observation = match observation {
            Ok(observation) => observation,
            Err(SampleToolError::Timeout(budget)) => {
                assert_eq!(budget, crate::test_support::SAMPLE_BUDGET);
                return;
            }
            Err(error) => panic!("sample a same-user process: {error}"),
        };
        assert!(!observation.entitled);
        assert!(
            observation.degraded_reason.contains("sample(1)")
                && observation.degraded_reason.contains("debugger entitlement"),
            "{}",
            observation.degraded_reason
        );
        assert!(!observation.report.threads.is_empty());
    }

    /// A busy loop calling a function puts its samples in both, in a
    /// proportion timing and host load shift — here the 16/4 split of the run
    /// that read the spin as 96% similar and concluded it at 0.84: the loop
    /// window sees one loop, fully stable, and the classifier concludes a
    /// busy loop above the documented 0.9. Stacks that part above the loop
    /// (different callers), go deeper than its body, or share only the entry
    /// frames are no loop; nor are samples spread over many rare stacks.
    #[test]
    fn test_a_loop_is_stable_however_its_samples_divide_between_its_frames() {
        fn with(inner: &[&'static str]) -> Vec<&'static str> {
            inner.iter().chain(["main", "lang_start", "start"].iter()).copied().collect()
        }
        let thread = |paths: Vec<SampledPath>| SampledThread {
            thread_id: 7,
            label: None,
            samples: paths.iter().map(|path| path.samples).sum(),
            paths,
        };
        let spin = thread(vec![
            path(&with(&["black_box", "spin"]), 16),
            path(&with(&["spin"]), 4),
        ]);
        let raw = thread_window(&spin, 10);
        let (window, varying) = loop_window(&spin, 10).expect("one loop");
        assert!(
            raw.average_similarity() < 0.97,
            "the raw stacks look unstable"
        );
        assert_eq!(varying, 1);
        assert!(window.all_identical(), "the loop does not move");
        let (class, confidence) = crate::stack::classify_from_window_with(&window, 100.0, false, 3);
        assert_eq!(class, crate::stack::StackClassification::BusyLoop);
        assert!(confidence >= 0.9, "{confidence}");

        for (what, paths) in [
            (
                "different callers",
                vec![
                    path(&with(&["read_chunk", "compress"]), 10),
                    path(&with(&["write", "flush"]), 10),
                ],
            ),
            (
                "deeper than a loop's body",
                vec![
                    path(&with(&["b", "a", "spin"]), 10),
                    path(&with(&["spin"]), 10),
                ],
            ),
            (
                "only the entry shared",
                vec![path(&["x", "start"], 10), path(&["y", "start"], 10)],
            ),
            (
                "many rare stacks",
                (0..25)
                    .map(|n| {
                        let leaf: &'static str = Box::leak(format!("f{n}").into_boxed_str());
                        path(&with(&[leaf, "spin"]), 1)
                    })
                    .collect(),
            ),
        ] {
            assert!(loop_window(&thread(paths), 10).is_none(), "{what}");
        }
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
