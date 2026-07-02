// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human response time to feedback requests.
//!
//! Implements `specs/Public/Session-Analytics.md` §"Average human response time
//! to feedback requests". This is the best-supported activity metric today: the
//! `feedback_requests` table already carries `created_at`, `updated_at` (set on
//! response), and a `status` discriminator, so latency + response rate are
//! computable now.
//!
//! Rules:
//!
//! - Latency is measured **per feedback request** (not per session): the delta
//!   between `created_at` (request opened) and `updated_at` (human responded),
//!   counted only for requests actually **answered by a human**.
//! - Requests **resolved by the Manager** on the user's behalf never went idle
//!   and are **excluded** entirely (neither numerator nor denominator).
//! - Requests that end by **cancellation, expiry, or session termination** are
//!   recorded as **non-responses** (they count in the denominator for the
//!   response rate but never as long response times).

use serde::{Deserialize, Serialize};

/// The terminal disposition of a feedback request, mirroring the
/// `feedback_requests.status` discriminator plus the Manager-resolved case that
/// MDM-M1 introduces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedbackStatus {
    /// Still open (no terminal disposition yet).
    Pending,
    /// A human answered the request.
    Answered,
    /// The request expired without a response.
    Expired,
    /// The request was withdrawn/cancelled.
    Withdrawn,
    /// The Manager resolved the question on the user's behalf. Excluded from the
    /// metric entirely (the session never went idle).
    ManagerResolved,
}

/// One feedback request's lifecycle, as projected from the `feedback_requests`
/// row (`created_at` / `updated_at` / `status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackRecord {
    /// The session the request belongs to (join key for per-session rollup).
    pub session_id: String,
    /// Request-open time (unix seconds).
    pub created_at: u64,
    /// Response/terminal time (unix seconds); the same as `created_at` when
    /// still pending.
    pub updated_at: u64,
    pub status: FeedbackStatus,
    /// The platform user that answered this request, when known. `None` for
    /// non-responses (Manager-resolved / expired / withdrawn / pending) and in
    /// OSS contexts with no authenticated identity. Platform-Analytics PM0 groups
    /// human-response latency by this responder (not the task owner) so a user's
    /// average response time reflects the questions *they* actually answered.
    pub responder_user_id: Option<String>,
}

impl FeedbackRecord {
    /// The human response latency in seconds, if this request was answered by a
    /// human. `None` for every other disposition (Manager-resolved, expired,
    /// withdrawn, pending) — those are non-responses, not long response times.
    pub fn human_response_secs(&self) -> Option<u64> {
        match self.status {
            FeedbackStatus::Answered => Some(self.updated_at.saturating_sub(self.created_at)),
            _ => None,
        }
    }

    /// Whether this record participates in the response-rate denominator. The
    /// Manager-resolved case is excluded entirely; everything else (answered,
    /// expired, withdrawn) counts as an opportunity to respond. Pending requests
    /// are not yet terminal and are excluded.
    pub fn counts_toward_rate(&self) -> bool {
        !matches!(
            self.status,
            FeedbackStatus::ManagerResolved | FeedbackStatus::Pending
        )
    }
}

/// The computed human-response summary over a set of feedback records.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HumanResponseSummary {
    /// Number of requests answered by a human.
    pub answered: u64,
    /// Number of terminal requests that count toward the rate denominator
    /// (answered + expired + withdrawn; excludes Manager-resolved & pending).
    pub eligible: u64,
    /// Mean human response latency across answered requests, seconds. `None`
    /// when nothing was answered.
    pub mean_response_secs: Option<f64>,
    /// Response rate = answered / eligible. `None` when there were no eligible
    /// requests.
    pub response_rate: Option<f64>,
}

/// Compute the human-response summary over the given feedback records.
pub fn summarize<'a>(
    records: impl IntoIterator<Item = &'a FeedbackRecord>,
) -> HumanResponseSummary {
    let mut answered = 0u64;
    let mut eligible = 0u64;
    let mut total_secs = 0u64;

    for r in records {
        if r.counts_toward_rate() {
            eligible += 1;
        }
        if let Some(secs) = r.human_response_secs() {
            answered += 1;
            total_secs += secs;
        }
    }

    HumanResponseSummary {
        answered,
        eligible,
        mean_response_secs: (answered > 0).then(|| total_secs as f64 / answered as f64),
        response_rate: (eligible > 0).then(|| answered as f64 / eligible as f64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(status: FeedbackStatus, created: u64, updated: u64) -> FeedbackRecord {
        FeedbackRecord {
            session_id: "s1".into(),
            created_at: created,
            updated_at: updated,
            status,
            responder_user_id: None,
        }
    }

    #[test]
    fn answered_contributes_latency_and_rate() {
        let records = vec![
            rec(FeedbackStatus::Answered, 100, 130), // 30s
            rec(FeedbackStatus::Answered, 200, 210), // 10s
            rec(FeedbackStatus::Expired, 300, 999),  // non-response
        ];
        let s = summarize(&records);
        assert_eq!(s.answered, 2);
        assert_eq!(s.eligible, 3);
        assert_eq!(s.mean_response_secs, Some(20.0));
        assert_eq!(s.response_rate, Some(2.0 / 3.0));
    }

    #[test]
    fn manager_resolved_is_fully_excluded() {
        let records = vec![
            rec(FeedbackStatus::Answered, 100, 120), // 20s
            rec(FeedbackStatus::ManagerResolved, 200, 900),
        ];
        let s = summarize(&records);
        assert_eq!(s.answered, 1);
        // Manager-resolved excluded from denominator, so eligible == 1.
        assert_eq!(s.eligible, 1);
        assert_eq!(s.mean_response_secs, Some(20.0));
        assert_eq!(s.response_rate, Some(1.0));
    }

    #[test]
    fn expiry_and_withdrawal_are_non_responses() {
        let records = vec![
            rec(FeedbackStatus::Expired, 0, 1000),
            rec(FeedbackStatus::Withdrawn, 0, 1000),
        ];
        let s = summarize(&records);
        assert_eq!(s.answered, 0);
        assert_eq!(s.eligible, 2);
        assert_eq!(s.mean_response_secs, None);
        assert_eq!(s.response_rate, Some(0.0));
    }
}
