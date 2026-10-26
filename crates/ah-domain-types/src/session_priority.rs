// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User-set session priority (`specs/Inbox-Prioritization.md`, Session
//! Priority).
//!
//! A session has one of four discrete levels. They are discrete, rather than a
//! number, so that the inbox order stays explainable ("high priority, cache
//! warm") and so that a boost can be defined as exactly one step.
//!
//! The same type is used on every surface: the CLI flag `--priority`, the
//! `AH_PRIORITY` environment variable, the `[inbox] default-priority`
//! configuration key, the REST contract (`priority` on sessions, on
//! `CreateTaskRequest` and on `PATCH /api/v1/sessions/{id}`), the session
//! record in the local database and the `PriorityChanged` timeline event. Each
//! of them spells a level as its lower-case name.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// How soon the user wants a session handled.
///
/// The variants are declared **most urgent first**, and the ordering is derived
/// from that declaration: `Urgent > High > Normal > Low`. Sorting a list in
/// descending order therefore puts `Urgent` first, which is the order the inbox
/// shows. The declaration order is load-bearing (the ordering and the SSZ tag
/// both read it), so a new level must be inserted at its rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "ssz", derive(ssz_derive::Encode, ssz_derive::Decode))]
#[cfg_attr(feature = "ssz", ssz(enum_behaviour = "tag"))]
#[serde(rename_all = "lowercase")]
pub enum SessionPriority {
    /// Always first. Reserved for the user: nothing raises a session here
    /// automatically.
    Urgent,
    /// Ahead of normal work.
    High,
    /// The default.
    #[default]
    Normal,
    /// Handled when nothing else waits.
    Low,
}

impl SessionPriority {
    /// Every level, most urgent first.
    pub const ALL: [SessionPriority; 4] = [
        SessionPriority::Urgent,
        SessionPriority::High,
        SessionPriority::Normal,
        SessionPriority::Low,
    ];

    /// The level's wire spelling (`urgent`, `high`, `normal`, `low`).
    pub fn as_str(self) -> &'static str {
        match self {
            SessionPriority::Urgent => "urgent",
            SessionPriority::High => "high",
            SessionPriority::Normal => "normal",
            SessionPriority::Low => "low",
        }
    }

    /// Numeric rank, larger meaning more urgent (`Low` is 0, `Urgent` is 3).
    ///
    /// Derived from the declaration position rather than written out per
    /// variant, so that the order has exactly one definition: the enum itself.
    pub fn rank(self) -> u8 {
        // `as u8` on a field-less enum is its declaration index (0 = Urgent).
        (Self::ALL.len() as u8 - 1) - self as u8
    }
}

impl Ord for SessionPriority {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl PartialOrd for SessionPriority {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SessionPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no priority level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSessionPriorityError {
    /// The rejected input, verbatim.
    pub input: String,
}

impl fmt::Display for ParseSessionPriorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown session priority '{}': expected one of urgent, high, normal, low",
            self.input
        )
    }
}

impl std::error::Error for ParseSessionPriorityError {}

impl FromStr for SessionPriority {
    type Err = ParseSessionPriorityError;

    /// Parse the exact lower-case spelling. This goes through the same serde
    /// deserializer the wire uses, so the CLI, the configuration and the REST
    /// body accept and reject exactly the same strings.
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        serde_json::from_value(serde_json::Value::String(input.to_string())).map_err(|_| {
            ParseSessionPriorityError {
                input: input.to_string(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each level round-trips through its lower-case string, the four levels
    /// are ordered urgent > high > normal > low, and an unknown string is
    /// rejected by the same deserializer that accepts the known ones.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#levels
    #[test]
    fn test_session_priority_serde_and_order() {
        let expected = [
            (SessionPriority::Urgent, "urgent"),
            (SessionPriority::High, "high"),
            (SessionPriority::Normal, "normal"),
            (SessionPriority::Low, "low"),
        ];
        for (level, spelling) in expected {
            let json = serde_json::to_value(level).expect("serialize");
            assert_eq!(json, serde_json::Value::String(spelling.to_string()));
            let back: SessionPriority = serde_json::from_value(json).expect("deserialize");
            assert_eq!(back, level);
            assert_eq!(level.to_string(), spelling);
            assert_eq!(spelling.parse::<SessionPriority>(), Ok(level));
        }

        // The order, pairwise and as a sort.
        assert!(SessionPriority::Urgent > SessionPriority::High);
        assert!(SessionPriority::High > SessionPriority::Normal);
        assert!(SessionPriority::Normal > SessionPriority::Low);
        let mut shuffled = vec![
            SessionPriority::Normal,
            SessionPriority::Low,
            SessionPriority::Urgent,
            SessionPriority::High,
        ];
        shuffled.sort_by(|a, b| b.cmp(a));
        assert_eq!(shuffled, SessionPriority::ALL.to_vec());
        assert_eq!(SessionPriority::default(), SessionPriority::Normal);

        // Rejection through the very deserializer used above: the wire, the
        // CLI parser and `FromStr` share it.
        for unknown in ["critical", "URGENT", "High", "", " normal"] {
            assert!(
                serde_json::from_value::<SessionPriority>(serde_json::Value::String(
                    unknown.to_string()
                ))
                .is_err(),
                "{unknown:?} must not deserialize"
            );
            let error = unknown.parse::<SessionPriority>().expect_err("rejected");
            assert_eq!(error.input, unknown);
            assert!(error.to_string().contains("urgent, high, normal, low"));
        }
    }
}
