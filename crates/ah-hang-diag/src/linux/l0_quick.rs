// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! L0 (Quick) classification for blocked processes.
//!
//! This module implements the L0 diagnostic level, which provides fast
//! classification within a 200ms budget. L0 uses readily available information
//! from the `/proc` filesystem:
//!
//! - Process state from `/proc/[pid]/stat`
//! - Current syscall from `/proc/[pid]/syscall`
//! - Wait channel from `/proc/[pid]/wchan`
//! - File descriptor types (particularly stdin, fd 0)
//!
//! # Performance Budget
//!
//! L0 classification must complete within 200ms (L0_BUDGET_MS). The
//! implementation prioritizes speed:
//!
//! 1. Read syscall first (single file read, most diagnostic value)
//! 2. Read wchan (single file read, supports syscall findings)
//! 3. Quick FD check (stdin only, avoid full enumeration)
//!
//! # Confidence Levels
//!
//! L0 classification confidence depends on evidence quality:
//!
//! - **0.9+**: TTY read syscall with matching wchan
//! - **0.8-0.9**: Syscall match with supporting wchan
//! - **0.7-0.8**: Syscall match alone (clear case like futex)
//! - **< 0.7**: Partial or conflicting evidence
//!
//! # Example
//!
//! ```ignore
//! use ah_hang_diag::linux::l0_quick::L0Classifier;
//! use ah_hang_diag::DiagnosticBudget;
//!
//! let classifier = L0Classifier::new();
//! let budget = DiagnosticBudget::l0();
//!
//! match classifier.classify(1234, &budget) {
//!     Ok(result) => {
//!         println!("Category: {}", result.category.description());
//!         println!("Confidence: {:.0}%", result.confidence * 100.0);
//!     }
//!     Err(e) => println!("Classification failed: {}", e),
//! }
//! ```

use crate::budget::DiagnosticBudget;
use crate::category::BlockedCategory;
use crate::classification::{BlockedInfo, Classification};
use crate::error::DiagError;

use super::syscall_map::{SyscallContext, classify_syscall_with_context};
use super::wchan_map::{WchanContext, classify_wchan_with_context};

use ah_proc_inspect::linux::procfs::stat::read_stat;
use ah_proc_inspect::linux::procfs::syscall::{SyscallState, read_syscall};
use ah_proc_inspect::linux::procfs::wchan::{WchanState, read_wchan};
use ah_proc_inspect::linux::procfs::{proc_path, process_exists};
use ah_proc_inspect::{FdType, ProcessState};

use std::fs;
use std::path::Path;

/// L0-level quick classifier for blocked processes.
///
/// This classifier provides fast classification within the 200ms L0 budget
/// by reading only essential information from `/proc`.
#[derive(Debug, Default)]
pub struct L0Classifier {
    // L0 classifier is intentionally stateless for simplicity.
    // All required information is read directly from /proc.
}

impl L0Classifier {
    /// Creates a new L0 classifier.
    pub fn new() -> Self {
        Self::default()
    }

    /// Performs L0 classification on the given process.
    ///
    /// This method attempts to classify the process within the given budget.
    /// If the budget expires, it returns partial results rather than failing.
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

        // Gather evidence (respecting budget)
        let evidence = self.gather_evidence(pid, budget)?;

        // Combine evidence into classification
        let classification = self.synthesize_classification(pid, evidence);

        Ok(classification)
    }

    /// Gathers evidence from various sources within the budget.
    ///
    /// The process-state read is taken before the budget is consulted at all.
    /// Every read here is one short `/proc` file read, but the budget is a
    /// *wall clock* started before this call, and a host loaded enough to
    /// spend L0's 200 ms between the two is exactly the host whose hangs most
    /// need classifying. Gating the first read on that clock made the whole of
    /// `L0Evidence` `None` there, and all-`None` evidence synthesizes to an
    /// `Unknown` at confidence 0.0 with nothing recorded -- a reading
    /// indistinguishable from a broken sampler, and one no later level can
    /// repair, because `Unknown` never supersedes and L1 refines this same
    /// classification. The state read cannot block and is the one the fallback
    /// in `synthesize_classification` keys on, so it always happens; the
    /// budget still curtails everything after it, which is what keeps L0 from
    /// starting another read once its time is gone. The engine takes the same
    /// care one level up, classifying the tree's first process before it
    /// consults the clock (`index > 0 && budget.is_expired()`).
    fn gather_evidence(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
    ) -> Result<L0Evidence, DiagError> {
        // 1. Read process state. This is cheap, cannot block, and provides a
        // useful fallback when syscall/wchan sampling races a short sleep or
        // poll interval -- so it is never skipped, and so it is taken here, in
        // the initializer, rather than assigned after it.
        let mut evidence = L0Evidence {
            process_state: self.read_process_state_safe(pid),
            ..Default::default()
        };

        // 2. Read syscall info (most important for classification)
        if !budget.is_expired() {
            evidence.syscall = self.read_syscall_safe(pid);
        } else {
            evidence.budget_curtailed = true;
        }

        // 3. Read wchan info (supports syscall findings)
        if !budget.is_expired() {
            evidence.wchan = self.read_wchan_safe(pid);
        } else {
            evidence.budget_curtailed = true;
        }

        // 4. Quick stdin FD type check (important for interactive detection)
        if !budget.is_expired() {
            evidence.stdin_type = self.check_stdin_type(pid);
        } else {
            evidence.budget_curtailed = true;
        }

        Ok(evidence)
    }

    /// Reads process state, returning None on error rather than failing.
    fn read_process_state_safe(&self, pid: u32) -> Option<ProcessState> {
        read_stat(pid).ok().map(|stat| stat.state())
    }

    /// Reads syscall info, returning None on error rather than failing.
    fn read_syscall_safe(&self, pid: u32) -> Option<SyscallEvidence> {
        match read_syscall(pid) {
            Ok(SyscallState::InSyscall(info)) => Some(SyscallEvidence {
                number: info.number,
                name: info.name,
            }),
            Ok(SyscallState::Running) => None, // Not in syscall
            Err(_) => None,                    // Error reading, treat as unknown
        }
    }

    /// Reads wchan info, returning None on error rather than failing.
    fn read_wchan_safe(&self, pid: u32) -> Option<String> {
        match read_wchan(pid) {
            Ok(WchanState::Waiting(wchan)) => Some(wchan),
            Ok(WchanState::Running) => None, // Not waiting
            Err(_) => None,                  // Error reading
        }
    }

    /// Checks the type of stdin (fd 0) for the process.
    fn check_stdin_type(&self, pid: u32) -> Option<FdType> {
        let fd_path = proc_path(pid, "fd/0");
        let fd_path = Path::new(&fd_path);

        // Read the symlink target
        let target = match fs::read_link(fd_path) {
            Ok(t) => t.to_string_lossy().to_string(),
            Err(_) => return None,
        };

        // Classify the FD type from the link target
        Some(classify_fd_target(&target))
    }

    /// Synthesizes a classification from gathered evidence.
    fn synthesize_classification(&self, pid: u32, evidence: L0Evidence) -> Classification {
        let mut category = BlockedCategory::Unknown;
        let mut confidence = 0.0f32;
        let mut evidence_strings = Vec::new();

        // Build context for classification
        let has_tty_stdin = evidence.stdin_type == Some(FdType::Tty);
        let stdin_type = evidence.stdin_type.unwrap_or(FdType::Unknown);

        // Process syscall evidence
        if let Some(ref syscall) = evidence.syscall {
            let ctx = SyscallContext {
                fd: Some(0), // Assume fd 0 for read syscall
                fd_type: evidence.stdin_type,
                is_stdin: true,
            };

            let syscall_classification = classify_syscall_with_context(syscall.number, &ctx);

            let syscall_name = syscall.name.as_deref().unwrap_or("unknown");
            evidence_strings.push(format!(
                "Syscall: {} (nr={}) -> {} ({:.0}% confidence)",
                syscall_name,
                syscall.number,
                syscall_classification.category.description(),
                syscall_classification.confidence * 100.0
            ));

            // Update category if this is stronger evidence
            if syscall_classification.confidence > confidence {
                category = syscall_classification.category;
                confidence = syscall_classification.confidence;
            }
        }

        // Process wchan evidence
        if let Some(ref wchan) = evidence.wchan {
            let ctx = WchanContext {
                has_tty_stdin,
                stdin_fd_type: Some(stdin_type),
                syscall_name: evidence.syscall.as_ref().and_then(|s| s.name.clone()),
            };

            let wchan_classification = classify_wchan_with_context(wchan, &ctx);

            evidence_strings.push(format!(
                "Wchan: {} -> {} ({:.0}% confidence)",
                wchan,
                wchan_classification.category.description(),
                wchan_classification.confidence * 100.0
            ));

            // Combine evidence: boost confidence if categories match
            if wchan_classification.category == category {
                // Evidence supports each other - boost confidence
                confidence = (confidence + wchan_classification.confidence * 0.5).min(0.95);
            } else if wchan_classification.confidence > confidence {
                // Wchan has stronger evidence - override
                category = wchan_classification.category;
                confidence = wchan_classification.confidence;
            }
        }

        // Add stdin type to evidence if detected
        if let Some(fd_type) = evidence.stdin_type {
            evidence_strings.push(format!("Stdin type: {}", fd_type.description()));
        }

        // Process-state-only samples can race syscall/wchan sampling in short
        // polling loops. Preserve that L0 evidence as a low-confidence
        // classification instead of collapsing to a zero-confidence unknown.
        if category == BlockedCategory::Unknown && confidence == 0.0 {
            match evidence.process_state {
                Some(ProcessState::Sleeping) => {
                    category = BlockedCategory::WaitingForEvent;
                    confidence = 0.5;
                    evidence_strings.push(
                        "Process state: sleeping -> waiting for timer, I/O, or event".to_string(),
                    );
                }
                Some(ProcessState::Running) => {
                    category = BlockedCategory::BusyLoop;
                    confidence = 0.5;
                    evidence_strings.push(
                        "Process state: running with no syscall/wchan evidence -> possible CPU-bound loop"
                            .to_string(),
                    );
                }
                _ => {}
            }
        } else if let Some(process_state) = evidence.process_state {
            evidence_strings.push(format!("Process state: {}", process_state.description()));
        }

        // If no evidence gathered, return unknown with low confidence
        if evidence_strings.is_empty() {
            evidence_strings.push("No syscall or wchan information available".to_string());
        }

        // Say when the clock, rather than the process, is why the reading is
        // thin: an `Unknown` with nothing behind it means a broken sampler,
        // and this is what tells the two apart.
        if evidence.budget_curtailed {
            evidence_strings.push(format!(
                "L0's {}ms budget expired before every source was read; this reading is \
                 what could be sampled in the time left",
                crate::budget::L0_BUDGET_MS
            ));
        }

        // Build the main thread info
        let thread_info = BlockedInfo::new(pid, category)
            .with_syscall(
                evidence.syscall.as_ref().and_then(|s| s.name.as_deref()).unwrap_or("unknown"),
            )
            .with_wchan(evidence.wchan.as_deref().unwrap_or("unknown"));

        Classification::new(category, confidence)
            .with_evidence_list(evidence_strings)
            .with_thread(thread_info)
    }
}

/// Evidence gathered during L0 classification.
#[derive(Debug, Default)]
struct L0Evidence {
    /// Process state from `/proc/[pid]/stat`, if readable.
    process_state: Option<ProcessState>,

    /// Syscall information, if the process is in a syscall.
    syscall: Option<SyscallEvidence>,

    /// Wait channel name, if the process is waiting.
    wchan: Option<String>,

    /// Type of stdin (fd 0), if readable.
    stdin_type: Option<FdType>,

    /// Whether L0's wall-clock budget expired before some read was attempted.
    /// Recorded so that a thin reading says it was cut short rather than
    /// presenting itself as all the evidence there was.
    budget_curtailed: bool,
}

/// Syscall evidence from /proc/[pid]/syscall.
#[derive(Debug, Clone)]
struct SyscallEvidence {
    /// The syscall number.
    number: i64,

    /// The syscall name, if known.
    name: Option<String>,
}

/// Classifies an FD type from its /proc/[pid]/fd/N symlink target.
fn classify_fd_target(target: &str) -> FdType {
    if target.starts_with("/dev/pts/") || target.starts_with("/dev/tty") {
        FdType::Tty
    } else if target.starts_with("socket:[") {
        FdType::Socket
    } else if target.starts_with("pipe:[") {
        FdType::Pipe
    } else if target.starts_with("/") {
        FdType::File
    } else {
        FdType::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_l0_classifier_creation() {
        let classifier = L0Classifier::new();
        // Just verify it can be created
        let _ = classifier;
    }

    #[test]
    fn test_classify_fd_target_tty() {
        assert_eq!(classify_fd_target("/dev/pts/0"), FdType::Tty);
        assert_eq!(classify_fd_target("/dev/pts/12"), FdType::Tty);
        assert_eq!(classify_fd_target("/dev/tty"), FdType::Tty);
        assert_eq!(classify_fd_target("/dev/tty1"), FdType::Tty);
    }

    #[test]
    fn test_classify_fd_target_socket() {
        assert_eq!(classify_fd_target("socket:[12345]"), FdType::Socket);
    }

    #[test]
    fn test_classify_fd_target_pipe() {
        assert_eq!(classify_fd_target("pipe:[67890]"), FdType::Pipe);
    }

    #[test]
    fn test_classify_fd_target_file() {
        assert_eq!(classify_fd_target("/home/user/file.txt"), FdType::File);
        assert_eq!(classify_fd_target("/dev/null"), FdType::File);
    }

    #[test]
    fn test_classify_fd_target_unknown() {
        assert_eq!(
            classify_fd_target("anon_inode:[eventpoll]"),
            FdType::Unknown
        );
        assert_eq!(classify_fd_target("something_else"), FdType::Unknown);
    }

    #[test]
    fn test_l0_evidence_default() {
        let evidence = L0Evidence::default();
        assert!(evidence.syscall.is_none());
        assert!(evidence.wchan.is_none());
        assert!(evidence.stdin_type.is_none());
    }

    #[test]
    fn test_synthesize_empty_evidence() {
        let classifier = L0Classifier::new();
        let evidence = L0Evidence::default();

        let result = classifier.synthesize_classification(1234, evidence);

        assert_eq!(result.category, BlockedCategory::Unknown);
        assert!(result.confidence < 0.5);
        assert!(!result.evidence.is_empty());
    }

    #[test]
    fn test_synthesize_with_syscall_evidence() {
        let classifier = L0Classifier::new();
        let evidence = L0Evidence {
            process_state: None,
            syscall: Some(SyscallEvidence {
                number: 202, // futex
                name: Some("futex".to_string()),
            }),
            wchan: None,
            stdin_type: None,
            budget_curtailed: false,
        };

        let result = classifier.synthesize_classification(1234, evidence);

        assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
        assert!(result.confidence > 0.5);
    }

    #[test]
    fn test_synthesize_with_tty_stdin() {
        let classifier = L0Classifier::new();
        let evidence = L0Evidence {
            process_state: None,
            syscall: Some(SyscallEvidence {
                number: 0, // read
                name: Some("read".to_string()),
            }),
            wchan: Some("wait_woken".to_string()),
            stdin_type: Some(FdType::Tty),
            budget_curtailed: false,
        };

        let result = classifier.synthesize_classification(1234, evidence);

        assert_eq!(result.category, BlockedCategory::Interactive);
        assert!(result.confidence >= 0.8);
    }

    #[test]
    fn test_synthesize_sleeping_state_without_syscall_evidence() {
        let classifier = L0Classifier::new();
        let evidence = L0Evidence {
            process_state: Some(ProcessState::Sleeping),
            syscall: None,
            wchan: None,
            stdin_type: None,
            budget_curtailed: false,
        };

        let result = classifier.synthesize_classification(1234, evidence);

        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
        assert!(
            result.confidence >= 0.5,
            "sleeping process state fallback must satisfy CD-1 polling-loop confidence"
        );
        assert!(
            result.evidence.iter().any(|line| line.contains("Process state: sleeping")),
            "fallback evidence should explain the state-derived classification"
        );
    }

    #[test]
    fn test_synthesize_running_state_without_syscall_evidence() {
        let classifier = L0Classifier::new();
        let evidence = L0Evidence {
            process_state: Some(ProcessState::Running),
            syscall: None,
            wchan: None,
            stdin_type: None,
            budget_curtailed: false,
        };

        let result = classifier.synthesize_classification(1234, evidence);

        assert_eq!(result.category, BlockedCategory::BusyLoop);
        assert!(
            result.confidence >= 0.5,
            "running process state fallback must satisfy polling-loop CD-1 confidence"
        );
        assert!(
            !result.requires_intervention(),
            "process-state-only busy-loop evidence must remain below the intervention threshold"
        );
        assert!(
            result.evidence.iter().any(|line| line.contains("Process state: running")),
            "fallback evidence should explain the state-derived classification"
        );
    }

    /// An expired budget costs L0 its optional reads, not its reading.
    ///
    /// The old form of this test asserted only `is_ok()`, which an
    /// evidence-free `Unknown` satisfies -- and that is what L0 returned on a
    /// host loaded enough to spend the 200 ms before the first `/proc` read,
    /// taking `test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process`
    /// down with it. The budget is a wall clock; what L0 reports is a
    /// structural fact about the process. This asserts the floor that keeps
    /// the two apart: a live process still gets a named category, and the
    /// reading says the clock cut it short.
    #[test]
    fn test_l0_budget_costs_the_optional_reads_not_the_reading() {
        // Create an already-expired budget
        let budget = DiagnosticBudget::new(Duration::ZERO);
        let classifier = L0Classifier::new();

        // Note: This test uses the current process which exists
        let pid = std::process::id();
        let classification = classifier.classify(pid, &budget).expect("classify");

        assert_ne!(
            classification.category,
            BlockedCategory::Unknown,
            "an expired budget must not erase the state read: {classification:?}"
        );
        assert!(
            classification.evidence.iter().any(|line| line.contains("budget expired")),
            "the reading has to say the clock cut it short: {classification:?}"
        );
    }

    #[test]
    fn test_l0_nonexistent_process() {
        let budget = DiagnosticBudget::l0();
        let classifier = L0Classifier::new();

        // Use a very high PID unlikely to exist
        let result = classifier.classify(4000000000, &budget);

        assert!(matches!(result, Err(DiagError::ProcessNotFound(_))));
    }

    #[test]
    fn test_l0_classify_current_process() {
        let budget = DiagnosticBudget::l0();
        let classifier = L0Classifier::new();

        // Classify the current process (should succeed)
        let pid = std::process::id();
        let result = classifier.classify(pid, &budget);

        assert!(result.is_ok());
        let classification = result.ok();
        assert!(classification.is_some());
    }
}
