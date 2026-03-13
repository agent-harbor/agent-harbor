// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stall type classification for agent behavior analysis.
//!
//! This module defines [`StallType`], an enum representing different patterns
//! of agent stalling behavior. Each variant captures specific metrics about
//! the stall to help generate appropriate intervention messages.
//!
//! # Stall Types
//!
//! - **CompleteStall**: No activity at all for an extended period
//! - **AnalysisParalysis**: Making API calls but no workspace changes
//! - **ResearchLoop**: Reading files but not writing any changes
//! - **Thrashing**: Writing then deleting files repeatedly
//!
//! # Example
//!
//! ```
//! use ah_stall_detector::StallType;
//!
//! let stall = StallType::AnalysisParalysis {
//!     api_calls_without_progress: 15,
//!     duration_secs: 180,
//! };
//!
//! println!("Stall detected: {}", stall.description());
//! println!("Severity: {:?}", stall.severity());
//! ```

use std::fmt;

use serde::{Deserialize, Serialize};

/// Classification of stall patterns detected in agent behavior.
///
/// Each variant represents a distinct pattern of unproductive activity
/// and includes relevant metrics for diagnosis and intervention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StallType {
    /// No activity at all for an extended period.
    ///
    /// This indicates the agent may be completely stuck, waiting on external
    /// input, or experiencing a system issue (e.g., network timeout).
    CompleteStall {
        /// Duration in seconds with no activity.
        duration_secs: u64,
    },

    /// Making API calls but no workspace changes.
    ///
    /// The agent is actively thinking and querying external services but
    /// not making any progress on modifying the workspace. This often
    /// indicates overthinking or being stuck in a planning loop.
    AnalysisParalysis {
        /// Number of API calls made without producing workspace changes.
        api_calls_without_progress: u64,
        /// Duration in seconds of this pattern.
        duration_secs: u64,
    },

    /// Reading files but not writing any changes.
    ///
    /// The agent is actively reading workspace files but not producing
    /// any modifications. This can indicate being stuck in research mode
    /// without moving to implementation.
    ResearchLoop {
        /// Number of file reads without any writes.
        file_reads_without_writes: u64,
        /// Paths of files being repeatedly read (most recent ones).
        recent_read_paths: Vec<String>,
        /// Duration in seconds of this pattern.
        duration_secs: u64,
    },

    /// Writing then deleting files repeatedly.
    ///
    /// The agent is making changes but then immediately undoing them,
    /// indicating uncertainty or oscillating between approaches. This
    /// wastes resources and makes no net progress.
    Thrashing {
        /// Number of write-then-delete cycles detected.
        write_delete_cycles: u64,
        /// Paths of files being thrashed (most recent ones).
        thrashed_paths: Vec<String>,
        /// Duration in seconds of this pattern.
        duration_secs: u64,
    },
}

impl StallType {
    /// Returns a human-readable description of the stall type.
    ///
    /// This description is suitable for logging and debugging purposes.
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::CompleteStall { duration_secs } => {
                format!(
                    "Complete stall: no activity detected for {} seconds",
                    duration_secs
                )
            }
            Self::AnalysisParalysis {
                api_calls_without_progress,
                duration_secs,
            } => {
                format!(
                    "Analysis paralysis: {} API calls over {} seconds with no workspace changes",
                    api_calls_without_progress, duration_secs
                )
            }
            Self::ResearchLoop {
                file_reads_without_writes,
                duration_secs,
                ..
            } => {
                format!(
                    "Research loop: {} file reads over {} seconds with no writes",
                    file_reads_without_writes, duration_secs
                )
            }
            Self::Thrashing {
                write_delete_cycles,
                duration_secs,
                ..
            } => {
                format!(
                    "Thrashing: {} write-delete cycles over {} seconds",
                    write_delete_cycles, duration_secs
                )
            }
        }
    }

    /// Returns the severity level of this stall (1-5).
    ///
    /// Higher values indicate more concerning stall patterns that require
    /// more urgent intervention.
    ///
    /// - 1-2: Minor stalls, may resolve naturally
    /// - 3: Moderate stalls, intervention recommended
    /// - 4-5: Severe stalls, immediate intervention needed
    #[must_use]
    pub fn severity(&self) -> u8 {
        match self {
            Self::CompleteStall { duration_secs } => {
                if *duration_secs > 600 {
                    5 // More than 10 minutes - critical
                } else if *duration_secs > 300 {
                    4 // More than 5 minutes - severe
                } else {
                    3 // Default - moderate
                }
            }
            Self::AnalysisParalysis {
                api_calls_without_progress,
                duration_secs,
            } => {
                // Higher API calls = more wasted resources
                if *api_calls_without_progress > 20 || *duration_secs > 300 {
                    4
                } else if *api_calls_without_progress > 10 {
                    3
                } else {
                    2
                }
            }
            Self::ResearchLoop {
                file_reads_without_writes,
                duration_secs,
                ..
            } => {
                // Many reads without action is concerning but not critical
                if *file_reads_without_writes > 15 || *duration_secs > 300 {
                    3
                } else {
                    2
                }
            }
            Self::Thrashing {
                write_delete_cycles,
                ..
            } => {
                // Thrashing is always concerning as it indicates confusion
                if *write_delete_cycles > 5 { 4 } else { 3 }
            }
        }
    }

    /// Returns the duration in seconds since this stall pattern started.
    #[must_use]
    pub fn duration_secs(&self) -> u64 {
        match self {
            Self::CompleteStall { duration_secs } => *duration_secs,
            Self::AnalysisParalysis { duration_secs, .. } => *duration_secs,
            Self::ResearchLoop { duration_secs, .. } => *duration_secs,
            Self::Thrashing { duration_secs, .. } => *duration_secs,
        }
    }

    /// Returns a short label for this stall type.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::CompleteStall { .. } => "complete_stall",
            Self::AnalysisParalysis { .. } => "analysis_paralysis",
            Self::ResearchLoop { .. } => "research_loop",
            Self::Thrashing { .. } => "thrashing",
        }
    }

    /// Returns true if this stall type indicates active but unproductive work.
    ///
    /// This distinguishes between "doing nothing" (CompleteStall) and
    /// "doing something but making no progress" (other types).
    #[must_use]
    pub fn is_active_stall(&self) -> bool {
        !matches!(self, Self::CompleteStall { .. })
    }
}

impl fmt::Display for StallType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_complete_stall_description() {
        let stall = StallType::CompleteStall { duration_secs: 120 };
        assert!(stall.description().contains("120 seconds"));
        assert!(stall.description().contains("no activity"));
    }

    #[test]
    fn test_analysis_paralysis_description() {
        let stall = StallType::AnalysisParalysis {
            api_calls_without_progress: 15,
            duration_secs: 180,
        };
        assert!(stall.description().contains("15 API calls"));
        assert!(stall.description().contains("180 seconds"));
    }

    #[test]
    fn test_research_loop_description() {
        let stall = StallType::ResearchLoop {
            file_reads_without_writes: 10,
            recent_read_paths: vec!["src/main.rs".to_string()],
            duration_secs: 240,
        };
        assert!(stall.description().contains("10 file reads"));
        assert!(stall.description().contains("240 seconds"));
    }

    #[test]
    fn test_thrashing_description() {
        let stall = StallType::Thrashing {
            write_delete_cycles: 5,
            thrashed_paths: vec!["temp.rs".to_string()],
            duration_secs: 60,
        };
        assert!(stall.description().contains("5 write-delete cycles"));
        assert!(stall.description().contains("60 seconds"));
    }

    #[test]
    fn test_severity_levels() {
        // Complete stall severity scales with duration
        let short = StallType::CompleteStall { duration_secs: 100 };
        let medium = StallType::CompleteStall { duration_secs: 350 };
        let long = StallType::CompleteStall { duration_secs: 700 };

        assert_eq!(short.severity(), 3);
        assert_eq!(medium.severity(), 4);
        assert_eq!(long.severity(), 5);

        // Analysis paralysis severity
        let mild = StallType::AnalysisParalysis {
            api_calls_without_progress: 5,
            duration_secs: 60,
        };
        let moderate = StallType::AnalysisParalysis {
            api_calls_without_progress: 12,
            duration_secs: 120,
        };
        let severe = StallType::AnalysisParalysis {
            api_calls_without_progress: 25,
            duration_secs: 200,
        };

        assert_eq!(mild.severity(), 2);
        assert_eq!(moderate.severity(), 3);
        assert_eq!(severe.severity(), 4);

        // Research loop severity
        let mild_research = StallType::ResearchLoop {
            file_reads_without_writes: 5,
            recent_read_paths: vec![],
            duration_secs: 60,
        };
        let moderate_research = StallType::ResearchLoop {
            file_reads_without_writes: 20,
            recent_read_paths: vec![],
            duration_secs: 120,
        };

        assert_eq!(mild_research.severity(), 2);
        assert_eq!(moderate_research.severity(), 3);

        // Thrashing severity
        let mild_thrash = StallType::Thrashing {
            write_delete_cycles: 3,
            thrashed_paths: vec![],
            duration_secs: 60,
        };
        let severe_thrash = StallType::Thrashing {
            write_delete_cycles: 8,
            thrashed_paths: vec![],
            duration_secs: 120,
        };

        assert_eq!(mild_thrash.severity(), 3);
        assert_eq!(severe_thrash.severity(), 4);
    }

    #[test]
    fn test_labels() {
        assert_eq!(
            StallType::CompleteStall { duration_secs: 0 }.label(),
            "complete_stall"
        );
        assert_eq!(
            StallType::AnalysisParalysis {
                api_calls_without_progress: 0,
                duration_secs: 0
            }
            .label(),
            "analysis_paralysis"
        );
        assert_eq!(
            StallType::ResearchLoop {
                file_reads_without_writes: 0,
                recent_read_paths: vec![],
                duration_secs: 0
            }
            .label(),
            "research_loop"
        );
        assert_eq!(
            StallType::Thrashing {
                write_delete_cycles: 0,
                thrashed_paths: vec![],
                duration_secs: 0
            }
            .label(),
            "thrashing"
        );
    }

    #[test]
    fn test_is_active_stall() {
        assert!(!StallType::CompleteStall { duration_secs: 100 }.is_active_stall());

        assert!(
            StallType::AnalysisParalysis {
                api_calls_without_progress: 10,
                duration_secs: 100
            }
            .is_active_stall()
        );

        assert!(
            StallType::ResearchLoop {
                file_reads_without_writes: 5,
                recent_read_paths: vec![],
                duration_secs: 100
            }
            .is_active_stall()
        );

        assert!(
            StallType::Thrashing {
                write_delete_cycles: 3,
                thrashed_paths: vec![],
                duration_secs: 100
            }
            .is_active_stall()
        );
    }

    #[test]
    fn test_display_trait() {
        let stall = StallType::CompleteStall { duration_secs: 60 };
        let display = format!("{}", stall);
        assert_eq!(display, stall.description());
    }

    #[test]
    fn test_serialization() {
        let stall = StallType::AnalysisParalysis {
            api_calls_without_progress: 10,
            duration_secs: 120,
        };
        let json = serde_json::to_string(&stall);
        assert!(json.is_ok());

        let deserialized: Result<StallType, _> = serde_json::from_str(&json.unwrap_or_default());
        assert!(deserialized.is_ok());
        assert_eq!(
            deserialized.unwrap_or(StallType::CompleteStall { duration_secs: 0 }),
            stall
        );
    }
}
