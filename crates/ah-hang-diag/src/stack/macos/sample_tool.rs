// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running `sample(1)` and parsing its call-graph report.
//!
//! `sample <pid> <seconds> <interval-ms> -mayDie -file <path>` suspends the
//! target briefly every `interval-ms`, records every thread's user stack, and
//! writes a report whose `Call graph:` section is one tree per thread:
//!
//! ```text
//! Call graph:
//!     87 Thread_22798618   DispatchQueue_1: com.apple.main-thread  (serial)
//!     + 87 start  (in dyld) + 6992  [0x182e17e00]
//!     +   87 main  (in hang_deadlock) + 36  [0x1000d1c1c]
//!     +     87 __ulock_wait  (in libsystem_kernel.dylib) + 8  [0x183193af8]
//!     87 Thread_22798621
//!     + 87 thread_start  (in libsystem_pthread.dylib) + 8  [0x1831d0c1c]
//! ```
//!
//! Each line is `<samples> <frame>`; nesting is the column of the sample
//! count (the leading `+ | : !` characters are only tree drawing). A node's
//! samples minus its children's are the samples whose stack **ended** there,
//! so every node with a positive remainder is a distinct observed stack (a
//! "leaf path") with that weight. Frames at several offsets of one function
//! are collapsed by `sample` itself (`+ 12,0  [0x...,0x...]`), which is why
//! frames are compared by function, not by instruction address.
//!
//! The tool ships with macOS (`/usr/bin/sample`). It needs no entitlement to
//! sample a non-hardened process of the same user; for anything else it
//! exits non-zero with `sample cannot examine process ...`, which is
//! reported as a [`SampleToolError`] so the caller can degrade.
//!
//! Reference: `man 1 sample`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The system location of `sample(1)`.
pub const SAMPLE_TOOL_PATH: &str = "/usr/bin/sample";

/// The shortest sampling run `sample` accepts (its duration is whole seconds).
pub const MIN_SAMPLE_DURATION: Duration = Duration::from_secs(1);

/// Symbolication and report writing after the sampling second; measured at
/// ~0.1–0.2 s for small binaries, budgeted generously.
pub const SAMPLE_TOOL_OVERHEAD: Duration = Duration::from_millis(500);

/// The most of a `sample` report that is read. A report grows with the
/// target's threads and distinct stacks; a larger one is parsed as far as it
/// was read (a partial call graph is still evidence) rather than loaded
/// whole into the diagnosing process.
pub const MAX_REPORT_BYTES: u64 = 8 * 1024 * 1024;

/// The most of `sample`'s standard error that is kept for an error message.
const MAX_STDERR_BYTES: u64 = 16 * 1024;

/// One frame of a sampled stack.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SampledFrame {
    /// The function (`???` when unsymbolicated).
    pub symbol: String,
    /// The image it is in (`libsystem_kernel.dylib`, the executable, ...).
    pub module: Option<String>,
}

impl SampledFrame {
    /// `module!symbol`, or the symbol alone.
    pub fn display(&self) -> String {
        match &self.module {
            Some(module) => format!("{module}!{}", self.symbol),
            None => self.symbol.clone(),
        }
    }
}

/// One distinct stack observed for a thread, leaf (innermost) frame first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampledPath {
    /// Frames, innermost first.
    pub frames: Vec<SampledFrame>,
    /// How many samples ended in exactly this stack.
    pub samples: u32,
}

impl SampledPath {
    /// The innermost frame.
    pub fn leaf(&self) -> Option<&SampledFrame> {
        self.frames.first()
    }
}

/// Everything `sample` recorded for one thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampledThread {
    /// The 64-bit thread id (`Thread_<id>`).
    pub thread_id: u64,
    /// The rest of the header (dispatch queue, thread name), if any.
    pub label: Option<String>,
    /// Samples taken of this thread.
    pub samples: u32,
    /// Distinct stacks, most frequent first.
    pub paths: Vec<SampledPath>,
}

impl SampledThread {
    /// The most frequent stack.
    pub fn dominant(&self) -> Option<&SampledPath> {
        self.paths.first()
    }

    /// The share of samples spent in the most frequent stack (0.0–1.0).
    pub fn dominant_share(&self) -> f32 {
        match (self.dominant(), self.samples) {
            (Some(path), total) if total > 0 => path.samples as f32 / total as f32,
            _ => 0.0,
        }
    }
}

/// A parsed `sample` report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleReport {
    /// Every sampled thread, in report order.
    pub threads: Vec<SampledThread>,
}

/// Why `sample` produced no report.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SampleToolError {
    /// The tool is not installed at the expected path.
    #[error("sample(1) is not available at {0}")]
    Unavailable(String),
    /// The kernel refused (hardened or other-user process).
    #[error("sample(1) may not examine pid {pid}: {message}")]
    PermissionDenied {
        /// The target.
        pid: u32,
        /// The tool's message.
        message: String,
    },
    /// The process is gone.
    #[error("sample(1): pid {0} is no longer running")]
    ProcessNotFound(u32),
    /// The run did not finish within its budget and was killed.
    #[error("sample(1) did not finish within {0:?} and was killed")]
    Timeout(Duration),
    /// The caller cancelled the diagnosis.
    #[error("sampling was cancelled")]
    Cancelled,
    /// Another failure (non-zero exit, unreadable report, ...).
    #[error("sample(1) failed: {0}")]
    Failed(String),
}

/// Parse one call-graph line: `(column of the count, count, text)`.
fn split_line(line: &str) -> Option<(usize, u32, &str)> {
    let prefix_len = line
        .char_indices()
        .find(|(_, c)| !matches!(c, ' ' | '+' | '|' | ':' | '!'))
        .map(|(index, _)| index)?;
    let rest = &line[prefix_len..];
    let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if digits == 0 {
        return None;
    }
    let count = rest[..digits].parse().ok()?;
    Some((prefix_len, count, rest[digits..].trim_start()))
}

/// Parse a frame's text: `symbol  (in module) + offset  [0xaddr]`.
fn parse_frame(text: &str) -> SampledFrame {
    match text.split_once("  (in ") {
        Some((symbol, rest)) => SampledFrame {
            symbol: symbol.trim().to_string(),
            module: rest.split_once(')').map(|(module, _)| module.trim().to_string()),
        },
        None => {
            // `??? [0x...]` style frames, or a bare address.
            let symbol = text.split_once("  [").map_or(text, |(symbol, _)| symbol);
            SampledFrame {
                symbol: symbol.trim().to_string(),
                module: None,
            }
        }
    }
}

#[derive(Debug)]
struct Node {
    frame: SampledFrame,
    count: u32,
    children: Vec<usize>,
}

/// One thread's call graph while it is being parsed: an arena of nodes and
/// the indices of its roots.
#[derive(Debug)]
struct ThreadGraph {
    thread_id: u64,
    label: Option<String>,
    samples: u32,
    nodes: Vec<Node>,
    roots: Vec<usize>,
}

impl ThreadGraph {
    fn finish(self) -> SampledThread {
        SampledThread {
            thread_id: self.thread_id,
            label: self.label,
            samples: self.samples,
            paths: leaf_paths(&self.nodes, &self.roots),
        }
    }
}

/// Parse a `sample` report's `Call graph:` section.
///
/// Malformed lines are skipped rather than failing the parse: a partial
/// call graph is still evidence.
pub fn parse_sample_report(report: &str) -> SampleReport {
    let mut threads = Vec::new();
    let mut lines = report.lines().skip_while(|line| line.trim() != "Call graph:");
    let _ = lines.next();

    let mut current: Option<ThreadGraph> = None;
    // The nesting stack: (column of the count, node index).
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut header_column = 0usize;

    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        let Some((column, count, text)) = split_line(line) else {
            continue;
        };
        if let Some(rest) = text.strip_prefix("Thread_") {
            threads.extend(current.take().map(ThreadGraph::finish));
            stack.clear();
            header_column = column;
            let id_len = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            let label = rest[id_len..].trim_start_matches(':').trim();
            current = Some(ThreadGraph {
                thread_id: rest[..id_len].parse().unwrap_or(0),
                label: (!label.is_empty()).then(|| label.to_string()),
                samples: count,
                nodes: Vec::new(),
                roots: Vec::new(),
            });
            continue;
        }
        let Some(graph) = current.as_mut() else {
            continue;
        };
        if column <= header_column {
            continue;
        }
        while stack.last().is_some_and(|&(col, _)| col >= column) {
            stack.pop();
        }
        let index = graph.nodes.len();
        graph.nodes.push(Node {
            frame: parse_frame(text),
            count,
            children: Vec::new(),
        });
        match stack.last() {
            Some(&(_, parent)) => {
                if let Some(parent) = graph.nodes.get_mut(parent) {
                    parent.children.push(index);
                }
            }
            None => graph.roots.push(index),
        }
        stack.push((column, index));
    }
    threads.extend(current.map(ThreadGraph::finish));
    SampleReport { threads }
}

/// Every stack that some samples ended in, with its weight, most frequent
/// first. Paths are built root → leaf and returned leaf first.
fn leaf_paths(nodes: &[Node], roots: &[usize]) -> Vec<SampledPath> {
    let mut paths = Vec::new();
    let mut pending: Vec<(usize, Vec<SampledFrame>)> =
        roots.iter().map(|&root| (root, Vec::new())).collect();
    while let Some((index, mut prefix)) = pending.pop() {
        let Some(node) = nodes.get(index) else {
            continue;
        };
        prefix.push(node.frame.clone());
        let children_total: u32 = node
            .children
            .iter()
            .filter_map(|&child| nodes.get(child))
            .map(|child| child.count)
            .sum();
        let own = node.count.saturating_sub(children_total);
        if own > 0 {
            let mut frames = prefix.clone();
            frames.reverse();
            paths.push(SampledPath {
                frames,
                samples: own,
            });
        }
        for &child in &node.children {
            pending.push((child, prefix.clone()));
        }
    }
    paths.sort_by(|a, b| b.samples.cmp(&a.samples));
    paths
}

/// Runs `sample(1)` against a process, bounded in wall-clock time.
#[derive(Debug, Clone)]
pub struct SampleTool {
    path: PathBuf,
}

impl Default for SampleTool {
    fn default() -> Self {
        Self::new(SAMPLE_TOOL_PATH)
    }
}

impl SampleTool {
    /// A runner for the `sample` binary at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Whether the tool is installed.
    pub fn is_available(&self) -> bool {
        self.path.is_file()
    }

    /// The tool's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Sample `pid` every `interval` for one second (the tool's minimum) and
    /// parse the report. The run is killed if it has not finished by
    /// `budget`, or as soon as `cancel` is set.
    ///
    /// # Errors
    ///
    /// See [`SampleToolError`].
    pub fn sample(
        &self,
        pid: u32,
        interval: Duration,
        budget: Duration,
        cancel: &AtomicBool,
    ) -> Result<SampleReport, SampleToolError> {
        if !self.is_available() {
            return Err(SampleToolError::Unavailable(
                self.path.display().to_string(),
            ));
        }
        let interval_ms = interval.as_millis().clamp(1, 1000).to_string();
        let report_path = unique_report_path(pid);
        let mut child = Command::new(&self.path)
            .arg(pid.to_string())
            .arg(MIN_SAMPLE_DURATION.as_secs().to_string())
            .arg(&interval_ms)
            .arg("-mayDie")
            .arg("-file")
            .arg(&report_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                SampleToolError::Failed(format!("spawn {}: {error}", self.path.display()))
            })?;

        let deadline = Instant::now() + budget;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&report_path);
                    return Err(SampleToolError::Failed(format!("wait for sample: {error}")));
                }
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&report_path);
                return Err(SampleToolError::Cancelled);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&report_path);
                return Err(SampleToolError::Timeout(budget));
            }
            std::thread::sleep(Duration::from_millis(20));
        };

        let mut stderr = Vec::new();
        if let Some(pipe) = child.stderr.take() {
            let _ = pipe.take(MAX_STDERR_BYTES).read_to_end(&mut stderr);
        }
        let stderr = String::from_utf8_lossy(&stderr);
        let report = read_report(&report_path);
        let _ = std::fs::remove_file(&report_path);
        if !status.success() {
            let message = stderr.trim().to_string();
            return Err(if message.contains("no longer appears to be running") {
                SampleToolError::ProcessNotFound(pid)
            } else if message.contains("appropriate privileges")
                || message.contains("cannot examine")
            {
                SampleToolError::PermissionDenied { pid, message }
            } else {
                SampleToolError::Failed(format!("exit {status}: {message}"))
            });
        }
        let report =
            report.map_err(|error| SampleToolError::Failed(format!("read the report: {error}")))?;
        let parsed = parse_sample_report(&report);
        if parsed.threads.is_empty() {
            return Err(SampleToolError::Failed(
                "the report contains no call graph".to_string(),
            ));
        }
        Ok(parsed)
    }
}

/// Read at most [`MAX_REPORT_BYTES`] of the report at `path`.
fn read_report(path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MAX_REPORT_BYTES).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn unique_report_path(pid: u32) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "ah-hang-diag-sample-{}-{pid}-{}.txt",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEADLOCK_REPORT: &str = "Analysis of sampling hang_deadlock (pid 80703) every 10 milliseconds
Process:         hang_deadlock [80703]
----

Call graph:
    87 Thread_22798618   DispatchQueue_1: com.apple.main-thread  (serial)
    + 87 start  (in dyld) + 6992  [0x182e17e00]
    +   87 main  (in hang_deadlock) + 36  [0x1000d1c1c]
    +     87 std::thread::join_handle::JoinHandle$LT$T$GT$::join::h6ee1556ec20c8576  (in hang_deadlock) + 40  [0x1000cd458]
    +       87 _pthread_join  (in libsystem_pthread.dylib) + 616  [0x1831d8114]
    +         87 __ulock_wait  (in libsystem_kernel.dylib) + 8  [0x183193af8]
    87 Thread_22798621
    + 87 thread_start  (in libsystem_pthread.dylib) + 8  [0x1831d0c1c]
    +   87 std::sync::poison::mutex::Mutex$LT$T$GT$::lock::h8277503c963c9ac6  (in hang_deadlock) + 28  [0x1000cd404]
    +     87 _pthread_mutex_firstfit_lock_wait  (in libsystem_pthread.dylib) + 84  [0x1831d2e9c]
    +       87 __psynch_mutexwait  (in libsystem_kernel.dylib) + 8  [0x1831949dc]
    86 Thread_22798622
      86 thread_start  (in libsystem_pthread.dylib) + 8  [0x1831d0c1c]
        84 nanosleep  (in libsystem_c.dylib) + 220  [0x183071cc0]
        + 84 __semwait_signal  (in libsystem_kernel.dylib) + 8  [0x183195308]
        1 core::hint::black_box::hc25a9f7cd6b4a417  (in hang_busyloop_cpu) + 12,0  [0x104d686b8,0x104d686ac]
        1 ???  (in <unknown binary>)  [0x1234]

Total number in stack (recursive counted multiple, when >=5):
";

    #[test]
    fn test_sample_tool_report_parses_threads_paths_and_weights() {
        let report = parse_sample_report(DEADLOCK_REPORT);
        assert_eq!(report.threads.len(), 3, "{report:#?}");

        let main = &report.threads[0];
        assert_eq!(main.thread_id, 22_798_618);
        assert_eq!(
            main.label.as_deref(),
            Some("DispatchQueue_1: com.apple.main-thread  (serial)")
        );
        assert_eq!(main.samples, 87);
        assert_eq!(main.paths.len(), 1);
        let leaf = main.paths[0].leaf().expect("leaf");
        assert_eq!(leaf.symbol, "__ulock_wait");
        assert_eq!(leaf.module.as_deref(), Some("libsystem_kernel.dylib"));
        assert_eq!(
            main.paths[0].frames.last().map(|f| f.symbol.as_str()),
            Some("start")
        );
        assert!((main.dominant_share() - 1.0).abs() < f32::EPSILON);

        let worker = &report.threads[1];
        assert_eq!(
            worker.paths[0].leaf().map(|f| f.symbol.as_str()),
            Some("__psynch_mutexwait")
        );

        // A thread whose samples split between three stacks: the weights
        // are the samples that ended at each node, most frequent first.
        let mixed = &report.threads[2];
        assert_eq!(mixed.samples, 86);
        let weights: Vec<u32> = mixed.paths.iter().map(|p| p.samples).collect();
        assert_eq!(weights, vec![84, 1, 1]);
        assert_eq!(
            mixed.paths[0].leaf().map(|f| f.symbol.as_str()),
            Some("__semwait_signal")
        );
        assert!(mixed.dominant_share() > 0.97);
        assert!(
            mixed.paths.iter().any(|p| p.leaf().is_some_and(
                |f| f.symbol == "???" && f.module.as_deref() == Some("<unknown binary>")
            )),
            "{mixed:#?}"
        );
    }

    #[test]
    fn a_report_without_a_call_graph_has_no_threads() {
        assert!(parse_sample_report("sample cannot examine process 1").threads.is_empty());
        assert!(parse_sample_report("").threads.is_empty());
    }

    /// A report larger than the bound is read only up to it.
    #[test]
    fn an_oversized_report_is_read_only_up_to_the_bound() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("report.txt");
        let size = usize::try_from(MAX_REPORT_BYTES).expect("fits") + 4096;
        std::fs::write(&path, vec![b'x'; size]).expect("write");
        let read = read_report(&path).expect("read");
        assert_eq!(read.len() as u64, MAX_REPORT_BYTES);
    }

    #[test]
    fn test_no_sample_graceful() {
        let tool = SampleTool::new("/nonexistent/ah-hang-diag/sample");
        assert!(!tool.is_available());
        let result = tool.sample(
            1,
            Duration::from_millis(10),
            Duration::from_secs(2),
            &AtomicBool::new(false),
        );
        assert!(
            matches!(result, Err(SampleToolError::Unavailable(_))),
            "{result:?}"
        );
    }
}
