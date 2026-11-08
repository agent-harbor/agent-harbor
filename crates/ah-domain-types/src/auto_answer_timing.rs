// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `--auto-answer-timing`: **when** the Manager's decision for a waiting item
//! is evaluated (`specs/Inbox-Prioritization.md` § "Deadline-anchored
//! timing"). `--auto-answer` (`AutoAnswerCategory`) decides *whether* it may
//! answer; this decides *when*. One type for every surface: the CLI flag,
//! `AH_AUTO_ANSWER_TIMING`, `[manager] auto-answer-timing` and the REST
//! `manager.autoAnswerTiming`, each spelled in kebab case. The schedule
//! itself is `ah_manager_agent::decision::timing`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// When the Manager's decision for a waiting item is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AutoAnswerTiming {
    /// The elapsed-time schedule only (the default).
    #[default]
    Elapsed,
    /// At the cache deadline minus the fire margin, when the deadline
    /// applies; otherwise as `elapsed`.
    CacheDeadline,
    /// At whichever of the two comes first.
    Earliest,
}

impl AutoAnswerTiming {
    /// Every mode.
    pub const ALL: [AutoAnswerTiming; 3] = [
        AutoAnswerTiming::Elapsed,
        AutoAnswerTiming::CacheDeadline,
        AutoAnswerTiming::Earliest,
    ];

    /// The mode's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            AutoAnswerTiming::Elapsed => "elapsed",
            AutoAnswerTiming::CacheDeadline => "cache-deadline",
            AutoAnswerTiming::Earliest => "earliest",
        }
    }
}

impl fmt::Display for AutoAnswerTiming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An unknown auto-answer timing value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownAutoAnswerTiming(pub String);

impl fmt::Display for UnknownAutoAnswerTiming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown auto-answer timing {:?}: expected elapsed, cache-deadline or earliest",
            self.0
        )
    }
}

impl std::error::Error for UnknownAutoAnswerTiming {}

impl FromStr for AutoAnswerTiming {
    type Err = UnknownAutoAnswerTiming;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == value.trim())
            .ok_or_else(|| UnknownAutoAnswerTiming(value.to_string()))
    }
}
