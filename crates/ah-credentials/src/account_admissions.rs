// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The latest admission decision on each account, as the remote LLM proxy
//! leaves it in its store for `ah credentials status` (`MAS-AREQ9`,
//! `specs/Credentials-Management.md` § Weekly-window admission, the
//! **Observation** bullet: the gating window, the headroom the gate used and,
//! for a refusal, the reason).
//!
//! It is a file of the proxy host's store, like the latest bindings
//! ([`crate::account_bindings`]) and the account health file
//! ([`crate::account_health`]). Each record is made by [`LatestAdmission::of`]
//! from the [`AdmissionDecision`] the gate returned for the first slot of an
//! opening ([`crate::AdmittedSelection::evaluations`]): its numbers are the
//! gate's terms copied, never computed again, so the status surfaces and the
//! gate cannot disagree (`MAS-CON1`). Only numbers, closed vocabularies and
//! the time are recorded, keyed by `<agent>:<name>`; no content.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::admission::{AdmissionDecision, AdmissionOutcome};

/// The file's name in the credentials store.
pub const ACCOUNT_ADMISSIONS_FILE: &str = "account-admissions.json";

/// The file's `format`.
pub const ACCOUNT_ADMISSIONS_FORMAT: &str = "ah-account-admissions-v1";

/// The weekly gate's terms of one decision (`#mas-weekly-admission` § The
/// rule), in the weekly row's units (points of 100 for a percent-only row).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LatestWeeklyTerms {
    /// `C-hat_w`.
    pub capacity: f64,
    /// `C-hat_w * rf`, the remaining weekly quota.
    pub remaining: f64,
    /// `R(T_r)`, the tapered reserve (`OD-37`).
    pub reserve: f64,
    /// `T_r`, milliseconds to the weekly reset.
    pub time_left_ms: i64,
    /// The projected consumption of the live sessions and the candidate up
    /// to the reset.
    pub projected: f64,
}

/// One account's latest admission decision.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LatestAdmission {
    /// When the gate decided, on the proxy host's clock (Unix milliseconds).
    pub at_ms: i64,
    /// The window that gated the account: `five_hour` or `weekly`
    /// ([`crate::admission::GatingWindow::as_str`]).
    pub window: String,
    /// The account's 5-hour limit state at the decision (`present`,
    /// `absent`, `unknown`).
    pub five_hour_limit: String,
    /// `admitted`, `denied` or `unavailable`.
    pub outcome: String,
    /// For `denied`, the refusal's reason
    /// ([`crate::admission::RefusalReason::as_str`]); for `unavailable`, why
    /// the gate could not decide
    /// ([`crate::admission::UnavailableReason::as_str`]); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The live sessions on the account the decision counted (the candidate
    /// aside).
    pub live_sessions: u32,
    /// The gate load the candidate was tested with; absent when the gate
    /// could not decide. Not finite when the budget is not positive, and
    /// then absent from the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<f64>,
    /// The threshold it was tested against: 1, or `1 - h` while the 5-hour
    /// gate holds the account closed.
    pub threshold: f64,
    /// The headroom the gate used: `(1 - mu) R_eff` of the binding window
    /// for the 5-hour gate, the remaining weekly quota less the reserve for
    /// the weekly gate. Absent when the gate could not decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<f64>,
    /// The projected consumption tested against `budget`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected: Option<f64>,
    /// The weekly gate's terms, when it decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<LatestWeeklyTerms>,
}

impl LatestAdmission {
    /// The record of `decision`, made at `at_ms` with `live_sessions` live
    /// sessions on the account: each number is a field of the decision.
    pub fn of(decision: &AdmissionDecision, live_sessions: u32, at_ms: i64) -> Self {
        let (outcome, reason) = match decision.outcome {
            AdmissionOutcome::Admitted { .. } => ("admitted", None),
            AdmissionOutcome::Denied { .. } => (
                "denied",
                decision.refusal_reason().map(|reason| reason.as_str()),
            ),
            AdmissionOutcome::Unavailable { why } => ("unavailable", Some(why.as_str())),
        };
        Self {
            at_ms,
            window: decision.window.as_str().to_string(),
            five_hour_limit: decision.five_hour_limit.as_str().to_string(),
            outcome: outcome.to_string(),
            reason: reason.map(str::to_string),
            live_sessions,
            // JSON has no infinity: a load that is not finite is left out.
            load: decision.outcome.load().filter(|load| load.is_finite()),
            threshold: decision.threshold,
            budget: decision.headroom.map(|headroom| headroom.budget),
            projected: decision.headroom.map(|headroom| headroom.projected),
            weekly: decision.weekly.map(|weekly| LatestWeeklyTerms {
                capacity: weekly.capacity,
                remaining: weekly.remaining,
                reserve: weekly.reserve,
                time_left_ms: weekly.time_left_ms,
                projected: weekly.projected,
            }),
        }
    }
}

/// [`ACCOUNT_ADMISSIONS_FILE`]'s content.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AccountAdmissionsFile {
    /// [`ACCOUNT_ADMISSIONS_FORMAT`].
    pub format: String,
    /// The latest admission decision per `<agent>:<name>`.
    pub accounts: BTreeMap<String, LatestAdmission>,
}

impl Default for AccountAdmissionsFile {
    fn default() -> Self {
        Self {
            format: ACCOUNT_ADMISSIONS_FORMAT.to_string(),
            accounts: BTreeMap::new(),
        }
    }
}

/// The file's path in the store `credentials_dir`.
pub fn account_admissions_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(ACCOUNT_ADMISSIONS_FILE)
}

/// Read the file of `credentials_dir`; a missing, unparsable or foreign-format
/// file is `None`.
pub fn read_account_admissions(credentials_dir: &Path) -> Option<AccountAdmissionsFile> {
    std::fs::read(account_admissions_path(credentials_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AccountAdmissionsFile>(&bytes).ok())
        .filter(|file| file.format == ACCOUNT_ADMISSIONS_FORMAT)
}

/// Record `admissions` ((account id, record) pairs) as the latest of their
/// accounts in `credentials_dir` (mode `0600`, replaced atomically), keeping
/// the other accounts' records. A file that cannot be read starts afresh.
/// Nothing is written for an empty `admissions`.
pub async fn record_account_admissions(
    credentials_dir: &Path,
    admissions: impl IntoIterator<Item = (String, LatestAdmission)>,
) -> crate::Result<()> {
    let mut admissions = admissions.into_iter().peekable();
    if admissions.peek().is_none() {
        return Ok(());
    }
    let mut file = read_account_admissions(credentials_dir).unwrap_or_default();
    file.accounts.extend(admissions);
    crate::storage::atomic_write_private_file(
        &account_admissions_path(credentials_dir),
        &serde_json::to_vec_pretty(&file)?,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(outcome: &str, at_ms: i64) -> LatestAdmission {
        LatestAdmission {
            at_ms,
            window: "weekly".to_string(),
            five_hour_limit: "absent".to_string(),
            outcome: outcome.to_string(),
            reason: None,
            live_sessions: 1,
            load: Some(0.5),
            threshold: 1.0,
            budget: Some(10.0),
            projected: Some(5.0),
            weekly: None,
        }
    }

    /// A record round-trips, keeps the other accounts, replaces the same
    /// account's, an empty batch writes nothing and a foreign-format file
    /// reads as none.
    #[tokio::test]
    async fn t_admissions_round_trip_and_replace_per_account() {
        let dir = tempfile::tempdir().expect("tempdir");
        record_account_admissions(dir.path(), Vec::new()).await.expect("empty");
        assert_eq!(read_account_admissions(dir.path()), None);
        record_account_admissions(
            dir.path(),
            [
                ("claude:a".to_string(), record("admitted", 10)),
                ("claude:b".to_string(), record("denied", 10)),
            ],
        )
        .await
        .expect("write");
        record_account_admissions(dir.path(), [("claude:a".to_string(), record("denied", 30))])
            .await
            .expect("replace");
        let file = read_account_admissions(dir.path()).expect("file");
        assert_eq!(file.accounts["claude:a"], record("denied", 30));
        assert_eq!(file.accounts["claude:b"], record("denied", 10));
        std::fs::write(
            account_admissions_path(dir.path()),
            br#"{"format":"other","accounts":{}}"#,
        )
        .expect("write foreign");
        assert_eq!(read_account_admissions(dir.path()), None);
    }
}
