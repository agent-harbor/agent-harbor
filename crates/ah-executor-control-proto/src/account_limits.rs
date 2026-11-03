// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor → server account-limit reporting
//! (`specs/Account-Limits-Dashboard.md` § Multi-device synchronization,
//! "Executor → server"; milestone AL17 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! An enrolled executor observes provider limits through the proxies of the
//! sessions it runs, and records them in its own database. It reports them to
//! its server over the SVID-authenticated QUIC connection it already holds:
//! one [`ReportAccountLimitObservations`] per batch, on a fresh bidirectional
//! stream the executor opens, answered on the same stream with
//! [`AccountLimitObservationsReported`] (the cumulative acknowledgement, with
//! the server's estimate of this executor's clock skew) or
//! [`AccountLimitObservationsRefused`].
//!
//! This is the append-ack contract of the event spool
//! (`crates/ah-local-db/src/event_spool.rs`,
//! `crates/ah-rest-server/src/gateway_event_ingest.rs`) applied to the small
//! idempotent payload of `POST /api/v1/account-limits/observations:batch`:
//! the server stores a batch in one transaction and acknowledges it only
//! after the commit, and a replayed observation id is stored once.
//!
//! **Identity.** The server takes the observing device from the connection's
//! verified SVID, never from the payload: the observations are stored with
//! `device_id` = the executor id. [`ReportAccountLimitObservations::executor_id`]
//! is the executor's own claim, carried like `Heartbeat`'s, and a report whose
//! claim differs from the SVID is refused ([`EXECUTOR_MISMATCH_CODE`]).
//!
//! **Why the batch is JSON.** The batch is the REST route's
//! `AccountLimitObservationsBatch` (`ah-rest-api-contract`), carried as a JSON
//! value so this protocol crate stays free of the REST contract, as the
//! recording RPCs carry their bodies (`RecordingRpcPayload::body_json`).

use serde::{Deserialize, Serialize};

/// Executor → server: store one batch of this executor's limit observations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportAccountLimitObservations {
    /// The executor's own id, as its `Hello` claimed it. The server compares
    /// it with the connection's SVID and stores the observations under the
    /// SVID's id.
    pub executor_id: String,
    /// An `AccountLimitObservationsBatch` (`ah-rest-api-contract`): at most
    /// 500 observations in strictly increasing `local_seq` order, the time
    /// the executor sent it (`sent_at_ms`, on its own clock), its refreshed
    /// latest rows and (milestone AL39) the credential facts of the
    /// credentials it holds. It names no device.
    pub batch: serde_json::Value,
}

/// Server → executor: the batch is committed (or was already).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountLimitObservationsReported {
    /// The batch's last `local_seq` (0 for a batch of refreshed rows only).
    pub acked_through_seq: i64,
    /// The server's smoothed estimate of `server clock - executor clock`,
    /// which the executor applies to its own observations
    /// (spec § Multi-device synchronization, "Clock skew").
    pub clock_skew_ms: i64,
    /// The optional members of the batch the server stored (`facts`;
    /// milestone AL39), as the REST acknowledgement's `accepted` names them. A
    /// server older than AL39 names none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted: Vec<String>,
}

/// Server → executor: nothing of the batch was stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountLimitObservationsRefused {
    /// One of the `*_CODE` constants of this module. Never response text of
    /// another component.
    pub code: String,
    /// With [`LOCAL_SEQ_CONFLICT_CODE`]: the server's highest `local_seq` of
    /// this executor; the executor renumbers its unacknowledged observations
    /// above it and reports them again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_after_seq: Option<i64>,
}

/// Another observation of this executor is stored under one of the batch's
/// `local_seq` numbers: the executor lost or restored its database.
pub const LOCAL_SEQ_CONFLICT_CODE: &str = "local_seq_conflict";

/// The report's `executor_id` is not the connection's SVID identity.
pub const EXECUTOR_MISMATCH_CODE: &str = "executor_mismatch";

/// The batch is malformed: not a batch, more than 500 observations, a
/// `local_seq` out of order, or an observation the server cannot store.
pub const BAD_REQUEST_CODE: &str = "bad_request";

/// The server has no store for observations (a gateway without a database).
pub const UNAVAILABLE_CODE: &str = "unavailable";

/// The server's store failed; the executor reports the batch again later.
pub const INTERNAL_CODE: &str = "internal";

impl AccountLimitObservationsRefused {
    /// A refusal with `code` and no resume point.
    pub fn new(code: &str) -> Self {
        Self {
            code: code.to_string(),
            resume_after_seq: None,
        }
    }

    /// The `local_seq` conflict answer.
    pub fn local_seq_conflict(resume_after_seq: i64) -> Self {
        Self {
            code: LOCAL_SEQ_CONFLICT_CODE.to_string(),
            resume_after_seq: Some(resume_after_seq),
        }
    }

    /// Whether reporting the same batch later may succeed (the store failed,
    /// or there was none): the executor keeps it and retries with backoff.
    pub fn is_transient(&self) -> bool {
        self.code == INTERNAL_CODE || self.code == UNAVAILABLE_CODE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire names are stable and a conflict carries its resume point.
    #[test]
    fn report_and_answers_round_trip() {
        let report = ReportAccountLimitObservations {
            executor_id: "exec-1".to_string(),
            batch: serde_json::json!({"sent_at_ms": 1, "observations": []}),
        };
        let json = serde_json::to_string(&report).expect("serialize");
        assert!(json.contains("\"executorId\":\"exec-1\""), "{json}");
        assert_eq!(
            serde_json::from_str::<ReportAccountLimitObservations>(&json).expect("decode"),
            report
        );
        let refused = AccountLimitObservationsRefused::local_seq_conflict(7);
        let json = serde_json::to_string(&refused).expect("serialize");
        assert_eq!(json, r#"{"code":"local_seq_conflict","resumeAfterSeq":7}"#);
        assert!(!refused.is_transient());
        assert!(AccountLimitObservationsRefused::new(INTERNAL_CODE).is_transient());
        let plain = serde_json::to_string(&AccountLimitObservationsRefused::new(BAD_REQUEST_CODE))
            .expect("serialize");
        assert_eq!(plain, r#"{"code":"bad_request"}"#);
    }
}
