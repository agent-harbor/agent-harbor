// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! L1 (Detailed) wait analysis for blocked processes.
//!
//! This module implements the L1 diagnostic level, which provides detailed
//! classification within a 1 second budget. L1 extends L0 analysis with:
//!
//! - Per-thread syscall and wchan analysis
//! - Full file descriptor enumeration and correlation
//! - Stack hints when available
//! - Higher confidence scoring through evidence aggregation
//!
//! # Performance Budget
//!
//! L1 classification must complete within 1 second (L1_BUDGET_MS). The
//! implementation performs L0 first, then adds depth if confidence is low:
//!
//! 1. Run L0 classification first (200ms)
//! 2. If L0 confidence >= 0.7, return L0 result
//! 3. Otherwise, perform per-thread analysis
//! 4. Enumerate all FDs and correlate with blocking syscalls
//! 5. Aggregate evidence for final classification
//!
//! # Confidence Levels
//!
//! L1 classification can achieve higher confidence than L0:
//!
//! - **0.95+**: Multiple threads show consistent blocking pattern
//! - **0.9-0.95**: Syscall + wchan + FD type all match
//! - **0.8-0.9**: Strong evidence with minor ambiguity
//! - **0.7-0.8**: Reasonable evidence but some uncertainty
//! - **< 0.7**: Conflicting or insufficient evidence
//!
//! # Example
//!
//! ```ignore
//! use ah_hang_diag::linux::l1_wait::L1Classifier;
//! use ah_hang_diag::DiagnosticBudget;
//!
//! let classifier = L1Classifier::new();
//! let budget = DiagnosticBudget::l1();
//!
//! match classifier.classify(1234, &budget) {
//!     Ok(result) => {
//!         println!("Category: {}", result.category.description());
//!         println!("Confidence: {:.0}%", result.confidence * 100.0);
//!         println!("Threads analyzed: {}", result.threads.len());
//!     }
//!     Err(e) => println!("Classification failed: {}", e),
//! }
//! ```

use crate::budget::DiagnosticBudget;
use crate::category::BlockedCategory;
use crate::classification::{BlockedInfo, Classification};
use crate::error::DiagError;

use super::l0_quick::L0Classifier;
use super::syscall_map::{SyscallContext, classify_syscall_with_context};
use super::wchan_map::{WchanContext, classify_wchan_with_context};

use ah_proc_inspect::linux::procfs::syscall::{SyscallState, read_thread_syscall};
use ah_proc_inspect::linux::procfs::wchan::{WchanState, read_thread_wchan};
use ah_proc_inspect::linux::procfs::{proc_path, process_exists};
use ah_proc_inspect::{FdInfo, FdType, ProcessInspector};

use std::collections::HashMap;
use std::fs;
use std::time::Duration;

/// L1-level detailed wait classifier for blocked processes.
///
/// This classifier provides detailed classification within the 1 second L1
/// budget by performing per-thread analysis and FD correlation.
#[derive(Debug)]
pub struct L1Classifier {
    /// The L0 classifier used for initial quick classification.
    l0_classifier: L0Classifier,

    /// The process inspector used for thread and FD enumeration.
    inspector: ah_proc_inspect::LinuxProcessInspector,
}

impl Default for L1Classifier {
    fn default() -> Self {
        Self::new()
    }
}

impl L1Classifier {
    /// Creates a new L1 classifier.
    pub fn new() -> Self {
        Self {
            l0_classifier: L0Classifier::new(),
            inspector: ah_proc_inspect::LinuxProcessInspector::new(),
        }
    }

    /// Performs L1 classification on the given process.
    ///
    /// This method first attempts L0 classification. If L0 achieves high
    /// confidence, its result is returned immediately. Otherwise, detailed
    /// analysis is performed within the remaining budget.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    /// * `budget` - The time budget for classification
    ///
    /// # Returns
    ///
    /// A classification result with category, confidence, and evidence.
    ///
    /// # Errors
    ///
    /// - `DiagError::ProcessNotFound` - The process does not exist
    /// - `DiagError::PermissionDenied` - Insufficient permissions
    /// - `DiagError::InspectionError` - Error reading process information
    pub fn classify(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
    ) -> Result<Classification, DiagError> {
        // Quick existence check
        if !process_exists(pid) {
            return Err(DiagError::ProcessNotFound(pid));
        }

        // 1. Run L0 classification first
        let l0_budget = budget.child(Duration::from_millis(200));
        let l0_result = self.l0_classifier.classify(pid, &l0_budget)?;

        // 2. If L0 is high confidence or budget is tight, return L0 result
        if l0_result.confidence >= 0.7 || !budget.has_time_for(Duration::from_millis(500)) {
            return Ok(l0_result);
        }

        // 3. Perform detailed L1 analysis
        self.detailed_analysis(pid, budget, l0_result)
    }

    /// Performs L0 classification only (for use by the main classifier).
    pub fn classify_l0(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
    ) -> Result<Classification, DiagError> {
        self.l0_classifier.classify(pid, budget)
    }

    /// Refines L0 result with detailed analysis.
    ///
    /// This is called when L0 confidence is below threshold and we have
    /// budget remaining for deeper analysis.
    pub fn refine_l0(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
        l0_result: Classification,
    ) -> Result<Classification, DiagError> {
        self.detailed_analysis(pid, budget, l0_result)
    }

    /// Performs detailed L1 analysis.
    fn detailed_analysis(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
        l0_result: Classification,
    ) -> Result<Classification, DiagError> {
        let mut evidence = l0_result.evidence.clone();
        let mut threads = Vec::new();

        // Collect per-thread information
        let thread_results = self.analyze_threads(pid, budget);

        // Enumerate FDs for correlation
        let fd_map = self.enumerate_fds_as_map(pid);

        // Build thread info with FD correlation
        for (tid, thread_evidence) in thread_results {
            if budget.is_expired() {
                evidence.push("L1 analysis interrupted: budget expired".to_string());
                break;
            }

            let thread_info = self.classify_thread(tid, &thread_evidence, &fd_map);
            evidence.push(format!(
                "Thread {} -> {} ({:.0}% confidence)",
                tid,
                thread_info.category.description(),
                self.thread_confidence(&thread_evidence, &fd_map) * 100.0
            ));
            threads.push(thread_info);
        }

        // Synthesize final classification from all threads
        let (category, confidence) = self.aggregate_thread_classifications(&threads, &l0_result);

        // Add FD summary to evidence
        if !fd_map.is_empty() {
            let fd_summary = self.summarize_fds(&fd_map);
            evidence.push(fd_summary);
        }

        Ok(Classification::new(category, confidence)
            .with_evidence_list(evidence)
            .with_threads(threads))
    }

    /// Analyzes all threads of a process.
    fn analyze_threads(&self, pid: u32, budget: &DiagnosticBudget) -> Vec<(u32, ThreadEvidence)> {
        let mut results = Vec::new();

        // Get thread list
        let tids = match self.enumerate_thread_ids(pid) {
            Some(tids) => tids,
            None => return results,
        };

        for tid in tids {
            if budget.is_expired() {
                break;
            }

            let evidence = self.gather_thread_evidence(pid, tid);
            results.push((tid, evidence));
        }

        results
    }

    /// Enumerates thread IDs for a process.
    fn enumerate_thread_ids(&self, pid: u32) -> Option<Vec<u32>> {
        let task_dir = proc_path(pid, "task");
        let entries = fs::read_dir(&task_dir).ok()?;

        let tids: Vec<u32> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_string_lossy().parse().ok())
            .collect();

        if tids.is_empty() { None } else { Some(tids) }
    }

    /// Gathers evidence for a single thread.
    fn gather_thread_evidence(&self, pid: u32, tid: u32) -> ThreadEvidence {
        let mut evidence = ThreadEvidence::default();

        // Read syscall info for this thread
        if let Ok(SyscallState::InSyscall(info)) = read_thread_syscall(pid, tid) {
            evidence.syscall_number = Some(info.number);
            evidence.syscall_name = info.name;
        }

        // Read wchan for this thread
        if let Ok(WchanState::Waiting(wchan)) = read_thread_wchan(pid, tid) {
            evidence.wchan = Some(wchan);
        }

        evidence
    }

    /// Enumerates FDs as a map for quick lookup.
    fn enumerate_fds_as_map(&self, pid: u32) -> HashMap<u32, FdInfo> {
        match self.inspector.enumerate_fds(pid) {
            Ok(fds) => fds.into_iter().map(|fd| (fd.fd, fd)).collect(),
            Err(_) => HashMap::new(),
        }
    }

    /// Classifies a single thread based on its evidence and FD context.
    fn classify_thread(
        &self,
        tid: u32,
        evidence: &ThreadEvidence,
        fd_map: &HashMap<u32, FdInfo>,
    ) -> BlockedInfo {
        let mut category = BlockedCategory::Unknown;
        let mut best_confidence = 0.0f32;

        // Classify based on syscall
        if let Some(syscall_nr) = evidence.syscall_number {
            // Determine FD type if syscall is read/write on a known FD
            let ctx = self.build_syscall_context(syscall_nr, fd_map);
            let syscall_class = classify_syscall_with_context(syscall_nr, &ctx);

            if syscall_class.confidence > best_confidence {
                category = syscall_class.category;
                best_confidence = syscall_class.confidence;
            }
        }

        // Classify based on wchan
        if let Some(ref wchan) = evidence.wchan {
            let ctx = self.build_wchan_context(fd_map);
            let wchan_class = classify_wchan_with_context(wchan, &ctx);

            // If wchan matches syscall category, boost confidence
            if wchan_class.category == category {
                // Increase confidence when evidence agrees (value used for comparison)
                #[allow(unused_assignments)]
                {
                    best_confidence = (best_confidence + wchan_class.confidence * 0.5).min(0.95);
                }
            } else if wchan_class.confidence > best_confidence {
                category = wchan_class.category;
                // best_confidence is updated here for completeness, though not read after
                #[allow(unused_assignments)]
                {
                    best_confidence = wchan_class.confidence;
                }
            }
        }

        // Note: best_confidence is used for comparison above; the final value
        // isn't stored in BlockedInfo (which only tracks category per-thread).
        let _ = best_confidence;

        let mut info = BlockedInfo::new(tid, category);

        if let Some(ref name) = evidence.syscall_name {
            info = info.with_syscall(name);
        }
        if let Some(ref wchan) = evidence.wchan {
            info = info.with_wchan(wchan);
        }

        info
    }

    /// Builds syscall context from FD map.
    fn build_syscall_context(
        &self,
        syscall_nr: i64,
        fd_map: &HashMap<u32, FdInfo>,
    ) -> SyscallContext {
        // For read/write syscalls, try to determine FD type
        // Note: We don't have the actual FD from the syscall args here,
        // but we can check stdin for interactive detection
        if syscall_nr == 0 {
            // read syscall - check stdin
            if let Some(stdin_info) = fd_map.get(&0) {
                return SyscallContext::stdin(stdin_info.fd_type);
            }
        }

        SyscallContext::empty()
    }

    /// Builds wchan context from FD map.
    fn build_wchan_context(&self, fd_map: &HashMap<u32, FdInfo>) -> WchanContext {
        let stdin_type = fd_map.get(&0).map(|fd| fd.fd_type);
        let has_tty = stdin_type == Some(FdType::Tty);

        WchanContext {
            has_tty_stdin: has_tty,
            stdin_fd_type: stdin_type,
            syscall_name: None,
        }
    }

    /// Calculates confidence for a thread based on evidence and FD context.
    fn thread_confidence(&self, evidence: &ThreadEvidence, fd_map: &HashMap<u32, FdInfo>) -> f32 {
        let mut confidence = 0.0f32;

        if evidence.syscall_number.is_some() {
            confidence += 0.5;
        }
        if evidence.wchan.is_some() {
            confidence += 0.3;
        }
        if !fd_map.is_empty() {
            confidence += 0.1;
        }

        confidence.min(0.9)
    }

    /// Aggregates thread classifications into overall classification.
    fn aggregate_thread_classifications(
        &self,
        threads: &[BlockedInfo],
        l0_result: &Classification,
    ) -> (BlockedCategory, f32) {
        if threads.is_empty() {
            return (l0_result.category, l0_result.confidence);
        }

        // Count categories across threads. A thread classified `Unknown` (a
        // running thread shows no syscall or wait channel) is the absence of
        // evidence, not a reading: it dilutes the agreement below, but it
        // cannot outvote what L0 saw. Counted as a category, one running
        // thread "agreed" on `Unknown` at full confidence and overrode L0's
        // busy-loop reading, which also stopped the ladder before L2 could
        // sample its stack.
        let mut category_counts: HashMap<BlockedCategory, u32> = HashMap::new();
        for thread in threads {
            if thread.category != BlockedCategory::Unknown {
                *category_counts.entry(thread.category).or_insert(0) += 1;
            }
        }
        if category_counts.is_empty() {
            return (l0_result.category, l0_result.confidence);
        }

        // Find the dominant category
        let (dominant_category, count) = category_counts
            .into_iter()
            .max_by_key(|(_, count)| *count)
            .unwrap_or((l0_result.category, 1));

        // Calculate confidence based on thread agreement
        let agreement_ratio = count as f32 / threads.len() as f32;

        // Base confidence on thread agreement and L0 result
        let confidence = if dominant_category == l0_result.category {
            // Threads agree with L0 - boost confidence
            (l0_result.confidence + agreement_ratio * 0.2).min(0.95)
        } else if agreement_ratio >= 0.8 {
            // Strong thread agreement overrides L0
            0.8 + (agreement_ratio - 0.8)
        } else {
            // Mixed results - moderate confidence
            0.6 + agreement_ratio * 0.1
        };

        (dominant_category, confidence)
    }

    /// Creates a summary of FD types for evidence.
    fn summarize_fds(&self, fd_map: &HashMap<u32, FdInfo>) -> String {
        let mut type_counts: HashMap<FdType, u32> = HashMap::new();
        for fd in fd_map.values() {
            *type_counts.entry(fd.fd_type).or_insert(0) += 1;
        }

        let parts: Vec<String> = type_counts
            .into_iter()
            .map(|(fd_type, count)| format!("{}={}", fd_type.description(), count))
            .collect();

        format!("FDs: {} total ({})", fd_map.len(), parts.join(", "))
    }
}

/// Evidence gathered for a single thread.
#[derive(Debug, Default)]
struct ThreadEvidence {
    /// The syscall number the thread is blocked in, if any.
    syscall_number: Option<i64>,

    /// The syscall name, if known.
    syscall_name: Option<String>,

    /// The wait channel name, if any.
    wchan: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_l1_classifier_creation() {
        let classifier = L1Classifier::new();
        // Just verify it can be created
        let _ = classifier;
    }

    #[test]
    fn test_thread_evidence_default() {
        let evidence = ThreadEvidence::default();
        assert!(evidence.syscall_number.is_none());
        assert!(evidence.syscall_name.is_none());
        assert!(evidence.wchan.is_none());
    }

    #[test]
    fn test_l1_classify_current_process() {
        let budget = DiagnosticBudget::l1();
        let classifier = L1Classifier::new();

        // Classify the current process
        let pid = std::process::id();
        let result = classifier.classify(pid, &budget);

        assert!(result.is_ok());
        let classification = result.ok();
        assert!(classification.is_some());
    }

    #[test]
    fn test_l1_nonexistent_process() {
        let budget = DiagnosticBudget::l1();
        let classifier = L1Classifier::new();

        // Use a very high PID unlikely to exist
        let result = classifier.classify(4000000000, &budget);

        assert!(matches!(result, Err(DiagError::ProcessNotFound(_))));
    }

    #[test]
    fn test_l1_budget_respected() {
        // Create a minimal budget
        let budget = DiagnosticBudget::new(Duration::from_millis(50));
        let classifier = L1Classifier::new();

        let pid = std::process::id();
        let result = classifier.classify(pid, &budget);

        // Should still return a result (L0 or partial L1)
        assert!(result.is_ok());
    }

    #[test]
    fn test_aggregate_empty_threads() {
        let classifier = L1Classifier::new();
        let threads: Vec<BlockedInfo> = vec![];
        let l0_result = Classification::new(BlockedCategory::Unknown, 0.5);

        let (category, confidence) =
            classifier.aggregate_thread_classifications(&threads, &l0_result);

        // Should return L0 result when no threads
        assert_eq!(category, BlockedCategory::Unknown);
        assert!((confidence - 0.5).abs() < f32::EPSILON);
    }

    /// Threads that show nothing (`Unknown`: a running thread has no
    /// syscall or wait channel) leave L0's reading as it was, rather than
    /// overriding it at full confidence.
    #[test]
    fn test_aggregate_threads_that_show_nothing_keep_the_l0_reading() {
        let classifier = L1Classifier::new();
        let threads = vec![BlockedInfo::new(1, BlockedCategory::Unknown)];
        let l0_result = Classification::new(BlockedCategory::BusyLoop, 0.5);

        let (category, confidence) =
            classifier.aggregate_thread_classifications(&threads, &l0_result);

        assert_eq!(category, BlockedCategory::BusyLoop);
        assert!((confidence - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn test_aggregate_matching_threads() {
        let classifier = L1Classifier::new();
        let threads = vec![
            BlockedInfo::new(1, BlockedCategory::Interactive),
            BlockedInfo::new(2, BlockedCategory::Interactive),
            BlockedInfo::new(3, BlockedCategory::Interactive),
        ];
        let l0_result = Classification::new(BlockedCategory::Interactive, 0.7);

        let (category, confidence) =
            classifier.aggregate_thread_classifications(&threads, &l0_result);

        // Should have high confidence with matching threads
        assert_eq!(category, BlockedCategory::Interactive);
        assert!(confidence > 0.8);
    }

    #[test]
    fn test_aggregate_mixed_threads() {
        let classifier = L1Classifier::new();
        let threads = vec![
            BlockedInfo::new(1, BlockedCategory::Interactive),
            BlockedInfo::new(2, BlockedCategory::WaitingForEvent),
            BlockedInfo::new(3, BlockedCategory::Network),
        ];
        let l0_result = Classification::new(BlockedCategory::Interactive, 0.7);

        let (_category, confidence) =
            classifier.aggregate_thread_classifications(&threads, &l0_result);

        // Should have lower confidence with mixed threads
        // Interactive should still be dominant (tied but may be first in iteration)
        assert!(confidence < 0.9);
    }

    #[test]
    fn test_summarize_fds() {
        let classifier = L1Classifier::new();
        let mut fd_map = HashMap::new();
        fd_map.insert(0, FdInfo::new(0, FdType::Tty));
        fd_map.insert(1, FdInfo::new(1, FdType::Tty));
        fd_map.insert(2, FdInfo::new(2, FdType::Tty));
        fd_map.insert(3, FdInfo::new(3, FdType::Socket));

        let summary = classifier.summarize_fds(&fd_map);

        assert!(summary.contains("4 total"));
        assert!(summary.contains("tty"));
        assert!(summary.contains("socket"));
    }

    #[test]
    fn test_build_syscall_context_with_tty_stdin() {
        let classifier = L1Classifier::new();
        let mut fd_map = HashMap::new();
        fd_map.insert(0, FdInfo::new(0, FdType::Tty));

        let ctx = classifier.build_syscall_context(0, &fd_map); // read syscall

        assert!(ctx.is_stdin);
        assert_eq!(ctx.fd_type, Some(FdType::Tty));
    }

    /// `Unknown` is not a finding, and L1 must never return it as one.
    ///
    /// Every thread agreeing that none of them is in a wait this level
    /// recognises is exactly what a busy loop looks like from
    /// `/proc/<pid>/syscall` — it is in no syscall at all. The agreement
    /// arithmetic used to turn that into `Unknown` at 100%, which discarded
    /// L0's real reading and, through the engine's early stop, ended the
    /// ladder before L2 and L3 ever ran.
    #[test]
    fn an_agreed_unknown_never_overrides_what_l0_read() {
        let classifier = L1Classifier::new();
        let threads = vec![
            BlockedInfo::new(1, BlockedCategory::Unknown),
            BlockedInfo::new(2, BlockedCategory::Unknown),
        ];

        // L0 named it: L1 saw nothing it could name, so L0's reading stands.
        let l0 = Classification::new(BlockedCategory::BusyLoop, 0.5);
        let (category, confidence) = classifier.aggregate_thread_classifications(&threads, &l0);
        assert_eq!(category, BlockedCategory::BusyLoop);
        assert!((confidence - 0.5).abs() < f32::EPSILON, "{confidence}");

        // Neither level named it: L0's reading stands, unchanged — the
        // threads diluted nothing, because they counted for nothing.
        let l0 = Classification::new(BlockedCategory::Unknown, 0.9);
        let (category, confidence) = classifier.aggregate_thread_classifications(&threads, &l0);
        assert_eq!(category, BlockedCategory::Unknown);
        assert!((confidence - 0.9).abs() < f32::EPSILON, "{confidence}");

        // A category the threads *can* name still overrides a weaker L0.
        let threads = vec![
            BlockedInfo::new(1, BlockedCategory::Interactive),
            BlockedInfo::new(2, BlockedCategory::Interactive),
        ];
        let l0 = Classification::new(BlockedCategory::Unknown, 0.3);
        let (category, confidence) = classifier.aggregate_thread_classifications(&threads, &l0);
        assert_eq!(category, BlockedCategory::Interactive);
        assert!(confidence >= 0.8, "{confidence}");
    }

    #[test]
    fn test_build_wchan_context() {
        let classifier = L1Classifier::new();
        let mut fd_map = HashMap::new();
        fd_map.insert(0, FdInfo::new(0, FdType::Tty));

        let ctx = classifier.build_wchan_context(&fd_map);

        assert!(ctx.has_tty_stdin);
        assert_eq!(ctx.stdin_fd_type, Some(FdType::Tty));
    }

    /// "If L0 is high confidence or budget is tight, return L0 result"
    /// (`L1Classifier::classify`): with no time left, L1 hands back exactly
    /// what L0 read, however unsure, instead of starting a per-thread
    /// analysis it has no budget for.
    #[test]
    fn an_exhausted_budget_returns_the_l0_reading_unchanged() {
        let classifier = L1Classifier::new();
        let pid = std::process::id();
        let exhausted = DiagnosticBudget::new(Duration::ZERO);

        let l0 = classifier.classify_l0(pid, &exhausted).expect("the test process exists");
        let l1 = classifier.classify(pid, &exhausted).expect("the test process exists");

        assert!(l0.confidence < 0.7, "{l0:?}");
        assert_eq!(l1, l0);
    }

    /// L1 adds "Per-thread syscall and wchan analysis" and "Full file
    /// descriptor enumeration and correlation" (module documentation):
    /// refining a reading of the test process covers each of its threads,
    /// the main thread (whose id is the process id) among them, with a line
    /// of evidence per thread, and summarises the descriptors it holds.
    #[test]
    fn refinement_reads_every_thread_and_summarises_the_descriptors() {
        let classifier = L1Classifier::new();
        let pid = std::process::id();
        let l0 = Classification::new(BlockedCategory::BusyLoop, 0.5);

        let refined = classifier
            .refine_l0(pid, &DiagnosticBudget::infinite(), l0)
            .expect("the test process exists");

        let has_line = |prefix: &str| refined.evidence.iter().any(|l| l.starts_with(prefix));
        assert!(
            refined.threads.iter().any(|thread| thread.thread_id == pid),
            "{refined:?}"
        );
        assert!(has_line(&format!("Thread {pid} -> ")), "{refined:?}");
        assert!(has_line("FDs: "), "{refined:?}");
    }

    /// A thread's confidence grows with each kind of evidence L1 holds about
    /// it ("Higher confidence scoring through evidence aggregation", module
    /// documentation): with nothing read it is zero, the descriptor table
    /// adds to it both alone and on top of a syscall and a wait channel, and
    /// it stays within the 0 to 1 range of every confidence in this crate.
    #[test]
    fn thread_confidence_grows_with_each_kind_of_evidence() {
        let classifier = L1Classifier::new();
        let no_fds = HashMap::new();
        let mut fds = HashMap::new();
        fds.insert(0, FdInfo::new(0, FdType::Pipe));
        let blocked = ThreadEvidence {
            syscall_number: Some(0),
            syscall_name: Some("read".to_string()),
            wchan: Some("pipe_read".to_string()),
        };

        let nothing = classifier.thread_confidence(&ThreadEvidence::default(), &no_fds);
        let fds_only = classifier.thread_confidence(&ThreadEvidence::default(), &fds);
        let without_fds = classifier.thread_confidence(&blocked, &no_fds);
        let everything = classifier.thread_confidence(&blocked, &fds);

        assert!(nothing.abs() < f32::EPSILON, "{nothing}");
        assert!(fds_only > nothing, "{fds_only} <= {nothing}");
        assert!(without_fds > nothing, "{without_fds} <= {nothing}");
        assert!(everything > without_fds, "{everything} <= {without_fds}");
        assert!(everything > fds_only, "{everything} <= {fds_only}");
        assert!(everything <= 1.0, "{everything}");
    }

    /// When the threads agree on a category L0 did not name, "Strong thread
    /// agreement overrides L0" (`aggregate_thread_classifications`), at a
    /// confidence in the band of strong evidence that never passes 1, the
    /// top of the scale every confidence in this crate lives on.
    #[test]
    fn unanimous_threads_override_l0_with_a_strong_confidence_of_at_most_one() {
        let classifier = L1Classifier::new();
        let threads = [
            BlockedInfo::new(1, BlockedCategory::Network),
            BlockedInfo::new(2, BlockedCategory::Network),
            BlockedInfo::new(3, BlockedCategory::Network),
        ];
        let l0 = Classification::new(BlockedCategory::WaitingForEvent, 0.5);

        let (category, confidence) = classifier.aggregate_thread_classifications(&threads, &l0);

        assert_eq!(category, BlockedCategory::Network);
        assert!((0.8..=1.0).contains(&confidence), "{confidence}");
    }
}
