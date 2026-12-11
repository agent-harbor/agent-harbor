// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Classification results for hang diagnosis.
//!
//! This module defines the structures that represent the results of
//! classifying why a process is blocked. These include per-thread
//! details and an overall classification with confidence levels.

use crate::category::BlockedCategory;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Information about why a specific thread is blocked.
///
/// Each thread in a process may be blocked for different reasons.
/// This structure captures the details for a single thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BlockedInfo {
    /// The thread ID (TID) of the blocked thread.
    ///
    /// On Linux, this corresponds to the thread's entry in `/proc/[pid]/task/`.
    pub thread_id: u32,

    /// The category of blocking for this thread.
    pub category: BlockedCategory,

    /// Human-readable details about the blocking condition.
    ///
    /// This may include additional context such as:
    /// - The name of the file being read
    /// - The remote address of a network connection
    /// - The type of lock being waited for
    pub details: Option<String>,

    /// The name of the syscall the thread is blocked on, if known.
    ///
    /// Common values include: "read", "write", "poll", "epoll_wait",
    /// "futex", "nanosleep", "recvfrom", etc.
    pub syscall: Option<String>,

    /// The kernel wait channel (wchan) for the thread, if available.
    ///
    /// The wchan indicates which kernel function the thread is
    /// waiting in. This can provide additional insight into the
    /// nature of the block.
    ///
    /// Examples: "do_select", "unix_stream_read_generic", "futex_wait_queue"
    pub wchan: Option<String>,
}

impl BlockedInfo {
    /// Creates a new `BlockedInfo` with the given thread ID and category.
    pub fn new(thread_id: u32, category: BlockedCategory) -> Self {
        Self {
            thread_id,
            category,
            details: None,
            syscall: None,
            wchan: None,
        }
    }

    /// Sets the details field and returns self for builder-style construction.
    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }

    /// Sets the syscall field and returns self for builder-style construction.
    pub fn with_syscall(mut self, syscall: impl Into<String>) -> Self {
        self.syscall = Some(syscall.into());
        self
    }

    /// Sets the wchan field and returns self for builder-style construction.
    pub fn with_wchan(mut self, wchan: impl Into<String>) -> Self {
        self.wchan = Some(wchan.into());
        self
    }
}

/// The complete classification result for a process.
///
/// This structure represents the overall assessment of why a process
/// is blocked, including per-thread information and confidence metrics.
///
/// # Confidence Interpretation
///
/// The confidence field indicates how reliable the classification is:
/// - **0.9 - 1.0**: High confidence. Clear evidence supports the classification.
/// - **0.7 - 0.9**: Medium confidence. Some ambiguity exists but the
///   classification is likely correct.
/// - **0.0 - 0.7**: Low confidence. The classification should be treated
///   as tentative and may warrant deeper investigation by a diagnostic agent.
///
/// # Evidence
///
/// The evidence field contains human-readable strings describing the
/// observations that led to the classification. These are useful for
/// debugging and for providing context to higher-level systems.
#[derive(Debug, Clone)]
pub struct Classification {
    /// The overall category of why the process is blocked.
    ///
    /// This is determined by analyzing all threads and selecting the
    /// most significant or representative category.
    pub category: BlockedCategory,

    /// Confidence level of the classification (0.0 to 1.0).
    ///
    /// Higher values indicate more certainty in the classification.
    /// See the struct documentation for interpretation guidelines.
    pub confidence: f32,

    /// Evidence supporting this classification.
    ///
    /// Each string describes an observation that contributed to the
    /// classification decision. Examples:
    /// - "Thread 1234 blocked on read() from TTY /dev/pts/0"
    /// - "Output contains password prompt pattern"
    /// - "Multiple threads waiting on futex with same address"
    pub evidence: Vec<String>,

    /// Per-thread blocking information.
    ///
    /// Contains details about each thread that was analyzed.
    /// The main thread (TID == PID) is typically the first entry.
    pub threads: Vec<BlockedInfo>,

    /// When this classification was made.
    ///
    /// This timestamp can be used to determine if the classification
    /// is stale and needs to be refreshed.
    ///
    /// Note: This field is excluded from serialization since `Instant`
    /// cannot be serialized. Custom Serialize/Deserialize implementations
    /// handle this field specially.
    pub timestamp: Instant,
}

/// Custom Serialize implementation that excludes the timestamp field
/// since Instant cannot be serialized.
impl Serialize for Classification {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Classification", 4)?;
        state.serialize_field("category", &self.category)?;
        state.serialize_field("confidence", &self.confidence)?;
        state.serialize_field("evidence", &self.evidence)?;
        state.serialize_field("threads", &self.threads)?;
        state.end()
    }
}

/// Custom Deserialize implementation that sets timestamp to now.
impl<'de> Deserialize<'de> for Classification {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ClassificationHelper {
            category: BlockedCategory,
            confidence: f32,
            evidence: Vec<String>,
            threads: Vec<BlockedInfo>,
        }

        let helper = ClassificationHelper::deserialize(deserializer)?;
        Ok(Classification {
            category: helper.category,
            confidence: helper.confidence,
            evidence: helper.evidence,
            threads: helper.threads,
            timestamp: Instant::now(),
        })
    }
}

impl Classification {
    /// Creates a new classification with the given category and confidence.
    ///
    /// The timestamp is set to the current instant.
    pub fn new(category: BlockedCategory, confidence: f32) -> Self {
        Self {
            category,
            confidence: confidence.clamp(0.0, 1.0),
            evidence: Vec::new(),
            threads: Vec::new(),
            timestamp: Instant::now(),
        }
    }

    /// Creates an "unknown" classification with zero confidence.
    ///
    /// This is useful as a starting point when classification cannot
    /// be determined.
    pub fn unknown() -> Self {
        Self::new(BlockedCategory::Unknown, 0.0)
    }

    /// Adds an evidence string and returns self for builder-style construction.
    pub fn with_evidence(mut self, evidence: impl Into<String>) -> Self {
        self.evidence.push(evidence.into());
        self
    }

    /// Adds multiple evidence strings and returns self for builder-style construction.
    pub fn with_evidence_list(mut self, evidence: impl IntoIterator<Item = String>) -> Self {
        self.evidence.extend(evidence);
        self
    }

    /// Adds a blocked thread info and returns self for builder-style construction.
    pub fn with_thread(mut self, thread: BlockedInfo) -> Self {
        self.threads.push(thread);
        self
    }

    /// Adds multiple blocked thread infos and returns self for builder-style construction.
    pub fn with_threads(mut self, threads: impl IntoIterator<Item = BlockedInfo>) -> Self {
        self.threads.extend(threads);
        self
    }

    /// Returns whether this is a high-confidence classification.
    ///
    /// High confidence (>= 0.9) indicates the classification is reliable
    /// and can be acted upon without further investigation.
    pub fn is_high_confidence(&self) -> bool {
        self.confidence >= 0.9
    }

    /// Returns whether this is a medium-confidence classification.
    ///
    /// Medium confidence (0.7 - 0.9) indicates the classification is
    /// likely correct but may have some ambiguity.
    pub fn is_medium_confidence(&self) -> bool {
        self.confidence >= 0.7 && self.confidence < 0.9
    }

    /// Returns whether this is a low-confidence classification.
    ///
    /// Low confidence (< 0.7) indicates the classification should be
    /// treated as tentative and may warrant deeper investigation.
    pub fn is_low_confidence(&self) -> bool {
        self.confidence < 0.7
    }

    /// Returns the age of this classification.
    ///
    /// This can be used to determine if the classification is stale
    /// and needs to be refreshed.
    pub fn age(&self) -> std::time::Duration {
        self.timestamp.elapsed()
    }

    /// Returns whether this classification requires intervention.
    ///
    /// This combines the category's intervention requirement with
    /// confidence level to determine if action should be taken.
    pub fn requires_intervention(&self) -> bool {
        // Only intervene if we have medium or high confidence
        // and the category requires intervention
        self.confidence >= 0.7 && self.category.requires_intervention()
    }

    /// Returns a one-line summary of the classification.
    pub fn summary(&self) -> String {
        format!(
            "{} (confidence: {:.0}%, {} thread(s))",
            self.category.description(),
            self.confidence * 100.0,
            self.threads.len()
        )
    }
}

impl PartialEq for Classification {
    fn eq(&self, other: &Self) -> bool {
        // Timestamp is excluded from equality comparison
        self.category == other.category
            && (self.confidence - other.confidence).abs() < f32::EPSILON
            && self.evidence == other.evidence
            && self.threads == other.threads
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blocked_info_builder() {
        let info = BlockedInfo::new(1234, BlockedCategory::Interactive)
            .with_details("waiting for password input")
            .with_syscall("read")
            .with_wchan("tty_read");

        assert_eq!(info.thread_id, 1234);
        assert_eq!(info.category, BlockedCategory::Interactive);
        assert_eq!(info.details, Some("waiting for password input".to_string()));
        assert_eq!(info.syscall, Some("read".to_string()));
        assert_eq!(info.wchan, Some("tty_read".to_string()));
    }

    #[test]
    fn test_classification_builder() {
        let classification = Classification::new(BlockedCategory::Network, 0.85)
            .with_evidence("Thread blocked on recv()")
            .with_evidence("Socket connected to 10.0.0.1:443")
            .with_thread(BlockedInfo::new(100, BlockedCategory::Network));

        assert_eq!(classification.category, BlockedCategory::Network);
        assert!((classification.confidence - 0.85).abs() < f32::EPSILON);
        assert_eq!(classification.evidence.len(), 2);
        assert_eq!(classification.threads.len(), 1);
    }

    #[test]
    fn test_classification_confidence_clamping() {
        // Test that confidence is clamped to [0.0, 1.0]
        let high = Classification::new(BlockedCategory::Interactive, 1.5);
        assert!((high.confidence - 1.0).abs() < f32::EPSILON);

        let low = Classification::new(BlockedCategory::Interactive, -0.5);
        assert!(low.confidence.abs() < f32::EPSILON);
    }

    #[test]
    fn test_confidence_levels() {
        let high = Classification::new(BlockedCategory::Interactive, 0.95);
        assert!(high.is_high_confidence());
        assert!(!high.is_medium_confidence());
        assert!(!high.is_low_confidence());

        let medium = Classification::new(BlockedCategory::Interactive, 0.8);
        assert!(!medium.is_high_confidence());
        assert!(medium.is_medium_confidence());
        assert!(!medium.is_low_confidence());

        let low = Classification::new(BlockedCategory::Interactive, 0.5);
        assert!(!low.is_high_confidence());
        assert!(!low.is_medium_confidence());
        assert!(low.is_low_confidence());
    }

    #[test]
    fn test_requires_intervention() {
        // High confidence + intervention-required category
        let should_intervene = Classification::new(BlockedCategory::Interactive, 0.9);
        assert!(should_intervene.requires_intervention());

        // Low confidence + intervention-required category
        let low_confidence = Classification::new(BlockedCategory::Interactive, 0.5);
        assert!(!low_confidence.requires_intervention());

        // High confidence + non-intervention category
        let normal_poll = Classification::new(BlockedCategory::WaitingForEvent, 0.95);
        assert!(!normal_poll.requires_intervention());
    }

    #[test]
    fn test_unknown_classification() {
        let unknown = Classification::unknown();
        assert_eq!(unknown.category, BlockedCategory::Unknown);
        assert!(unknown.confidence.abs() < f32::EPSILON);
        assert!(unknown.evidence.is_empty());
        assert!(unknown.threads.is_empty());
    }

    #[test]
    fn test_classification_summary() {
        let classification = Classification::new(BlockedCategory::Interactive, 0.9)
            .with_thread(BlockedInfo::new(100, BlockedCategory::Interactive))
            .with_thread(BlockedInfo::new(101, BlockedCategory::WaitingForEvent));

        let summary = classification.summary();
        assert!(summary.contains("waiting for TTY input"));
        assert!(summary.contains("90%"));
        assert!(summary.contains("2 thread(s)"));
    }

    #[test]
    fn test_classification_serialization() {
        let classification = Classification::new(BlockedCategory::Network, 0.85)
            .with_evidence("Socket blocked")
            .with_thread(
                BlockedInfo::new(100, BlockedCategory::Network)
                    .with_syscall("recv")
                    .with_details("waiting for data"),
            );

        // Serialize to JSON
        let json = serde_json::to_string(&classification);
        assert!(json.is_ok(), "Failed to serialize Classification");

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {}", e),
        };

        // Deserialize back
        let deserialized: Result<Classification, _> = serde_json::from_str(&json_str);
        assert!(
            deserialized.is_ok(),
            "Failed to deserialize Classification: {:?}",
            deserialized.err()
        );

        // Verify round-trip equality (excluding timestamp)
        if let Ok(restored) = deserialized {
            assert_eq!(restored.category, classification.category);
            assert!((restored.confidence - classification.confidence).abs() < f32::EPSILON);
            assert_eq!(restored.evidence, classification.evidence);
            assert_eq!(restored.threads.len(), classification.threads.len());
        }
    }

    #[test]
    fn test_blocked_info_serialization() {
        let info = BlockedInfo::new(1234, BlockedCategory::FileIO)
            .with_syscall("read")
            .with_wchan("generic_file_read_iter")
            .with_details("reading /etc/passwd");

        // Serialize to JSON
        let json = serde_json::to_string(&info);
        assert!(json.is_ok(), "Failed to serialize BlockedInfo");

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {}", e),
        };

        // Deserialize back
        let deserialized: Result<BlockedInfo, _> = serde_json::from_str(&json_str);
        assert!(
            deserialized.is_ok(),
            "Failed to deserialize BlockedInfo: {:?}",
            deserialized.err()
        );

        if let Ok(restored) = deserialized {
            assert_eq!(restored, info);
        }
    }

    #[test]
    fn test_classification_age() {
        let classification = Classification::new(BlockedCategory::Unknown, 0.5);
        // Age should be very small immediately after creation
        assert!(classification.age().as_millis() < 100);
    }

    fn network_reading() -> Classification {
        Classification::new(BlockedCategory::Network, 0.75)
            .with_evidence("connect() to 10.0.0.1:443 in SYN_SENT")
            .with_thread(BlockedInfo::new(7, BlockedCategory::Network).with_syscall("connect"))
    }

    /// Two readings of the same thing are equal whenever they were made: the
    /// timestamp is the one field equality ignores.
    #[test]
    fn equal_readings_made_at_different_times_compare_equal() {
        let first = network_reading();
        let mut later = network_reading();
        later.timestamp = first.timestamp + std::time::Duration::from_secs(30);
        assert_eq!(first, later);
    }

    /// Every field but the timestamp takes part in equality: a reading that
    /// differs in any one of them alone is a different reading.
    #[test]
    fn readings_differing_in_one_field_compare_unequal() {
        let base = network_reading();

        let mut category = network_reading();
        category.category = BlockedCategory::FileIO;
        assert_ne!(base, category, "a different category");

        let mut confidence = network_reading();
        confidence.confidence = 0.5;
        assert_ne!(base, confidence, "a different confidence");

        let evidence = network_reading().with_evidence("and one more line");
        assert_ne!(base, evidence, "different evidence");

        let threads = network_reading().with_thread(BlockedInfo::new(8, BlockedCategory::Network));
        assert_ne!(base, threads, "different threads");
    }
}
