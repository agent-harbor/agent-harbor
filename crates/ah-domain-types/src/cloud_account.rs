// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-account records of the cloud-session launcher: **preflight
//! results** and **usage readings** (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Design: preflight, launcher and depletion policy (CLD-M3)", "Records in
//! the registry"; requirements CLD-AREQ5 and CLD-AREQ10).
//!
//! Both travel through the cloud-session registry of CLD-M2: the device's
//! table first, then the hub's, beside the session records of
//! [`crate::cloud_session`] (`POST /api/v1/cloud-sessions` carries them as
//! `preflights` and `usage`). Both stores apply the one merge rule here,
//! [`merge_account_record`]:
//!
//! - a preflight record is keyed by `(account, host)`, a usage reading by
//!   `account` ([`CloudAccountRecord::key`]);
//! - of two copies with one key, the copy with the higher time wins
//!   (`checked_at_ms`, `observed_at_ms`), a tie broken by the copy's
//!   canonical JSON, so the merge is the maximum of a total order:
//!   commutative, associative and idempotent.
//!
//! Every record carries its host, its account and its time, so a record read
//! on another host says where and when it was made. No field holds a secret:
//! there is no credential field, and the free text is refused when it looks
//! like one ([`CloudPreflightRecord::validate`]).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cloud_session::MAX_FACT_CHARS;

/// The most preflight records, and the most usage readings, one exchange
/// carries.
pub const CLOUD_ACCOUNT_MAX_RECORDS: usize = 500;
/// The most characters of an account label.
pub const MAX_ACCOUNT_LABEL_CHARS: usize = 64;
/// The most repositories one preflight lists (an account's queue spanned
/// about 60 repositories on 2026-12-10; 64 refused it).
pub const MAX_PREFLIGHT_REPOS: usize = 512;
/// The most checks one preflight lists.
pub const MAX_PREFLIGHT_CHECKS: usize = 16;
/// The most characters of a check's detail.
pub const MAX_CHECK_DETAIL_CHARS: usize = 1_000;
/// The highest utilization a reading may carry (above 1 while a limit is
/// exceeded; anything beyond this is not a reading).
pub const MAX_UTILIZATION: f64 = 10.0;

/// Whether `label` is an account label: lower-case letters, digits, `.`,
/// `_` and `-`, starting with a letter or digit, at most
/// [`MAX_ACCOUNT_LABEL_CHARS`] characters. A label is part of the canary
/// branch's name (`claude/canary-<label>`), so it must be a valid piece of a
/// git ref: no `..`, and it does not end with `.` or `.lock`.
pub fn is_account_label(label: &str) -> bool {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    label.chars().count() <= MAX_ACCOUNT_LABEL_CHARS
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && !label.contains("..")
        && !label.ends_with('.')
        && !label.ends_with(".lock")
}

/// A preflight check's outcome.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CloudCheckStatus {
    /// The check passed.
    Passed,
    /// The check failed; the preflight stops here.
    #[default]
    Failed,
    /// Not run, because an earlier check failed.
    Skipped,
}

impl CloudCheckStatus {
    /// The status's name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

/// One check of a preflight.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CloudPreflightCheck {
    /// The check's stable name (`login`, `github`, `repo-access`, `canary`,
    /// `headroom`).
    pub name: String,
    /// Its outcome.
    pub status: CloudCheckStatus,
    /// One line: what it found.
    #[serde(default)]
    pub detail: String,
}

/// One account's preflight, run on one host (spec § `ah cloud preflight`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CloudPreflightRecord {
    /// The account label ([`is_account_label`]).
    pub account: String,
    /// The host that ran it.
    pub host: String,
    /// When it ended, Unix milliseconds.
    pub checked_at_ms: i64,
    /// Whether every check passed.
    pub passed: bool,
    /// The failed check's name; empty when it passed.
    #[serde(default)]
    pub failed_check: String,
    /// The repositories it checked, as `host/owner/name`, sorted, unique.
    #[serde(default)]
    pub repos: Vec<String>,
    /// The batch size the headroom was checked against.
    #[serde(default)]
    pub batch_size: u32,
    /// The session share the headroom check used.
    #[serde(default)]
    pub session_share: f64,
    /// Where it came from: `configured`, or `calibrated from <n> samples`.
    #[serde(default)]
    pub session_share_source: String,
    /// The checks, in the order they ran.
    #[serde(default)]
    pub checks: Vec<CloudPreflightCheck>,
}

/// One window of a usage reading.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CloudUsageWindow {
    /// The used share, 0 to 1 (above 1 while the limit is exceeded).
    pub utilization: f64,
    /// When the window resets, Unix milliseconds.
    #[serde(default)]
    pub resets_at_ms: Option<i64>,
    /// `allowed`, `allowed_warning` or `rejected`; empty when not given.
    #[serde(default)]
    pub status: String,
}

/// One account's usage at one moment (spec § Usage readings).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CloudAccountUsageRecord {
    /// The account label ([`is_account_label`]).
    pub account: String,
    /// The host that read it.
    pub host: String,
    /// When the reading was observed, Unix milliseconds.
    pub observed_at_ms: i64,
    /// Where it came from: `session:<id>` or `account-limits`.
    pub source: String,
    /// The `five_hour` window, when the reading had one.
    #[serde(default)]
    pub five_hour: Option<CloudUsageWindow>,
    /// The `seven_day` window, when the reading had one.
    #[serde(default)]
    pub seven_day: Option<CloudUsageWindow>,
}

/// Why an account record may not be stored. Names the account (when it is a
/// valid label) and the field, never the field's value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cloud account {account}: {field} {reason}")]
pub struct InvalidAccountRecord {
    /// The account label, or `(invalid)`.
    pub account: String,
    /// The refused field.
    pub field: &'static str,
    /// Why.
    pub reason: String,
}

/// `value` is one line of at most `max` characters, and holds nothing
/// secret-shaped when `free_text`.
fn check_text(
    value: &str,
    max: usize,
    free_text: bool,
    refuse: &dyn Fn(String) -> InvalidAccountRecord,
) -> Result<(), InvalidAccountRecord> {
    if value.chars().count() > max {
        return Err(refuse(format!("is longer than {max} characters")));
    }
    if value.chars().any(char::is_control) {
        return Err(refuse(
            "is not one line (holds a control character)".to_string(),
        ));
    }
    if free_text {
        if let Some(found) = crate::secret_patterns::find_secrets(value).first() {
            return Err(refuse(format!(
                "looks like it holds a secret ({}); the registry never stores one",
                found.kind.label()
            )));
        }
    }
    Ok(())
}

/// The account label checked first: every other refusal names it.
fn checked_account(account: &str) -> Result<String, InvalidAccountRecord> {
    if is_account_label(account) {
        Ok(account.to_string())
    } else {
        Err(InvalidAccountRecord {
            account: "(invalid)".to_string(),
            field: "account",
            reason: "is not an account label (lower-case letters, digits, '.', '_', '-')"
                .to_string(),
        })
    }
}

fn check_host(
    host: &str,
    refuse: &dyn Fn(&'static str, String) -> InvalidAccountRecord,
) -> Result<(), InvalidAccountRecord> {
    if host.trim().is_empty() {
        return Err(refuse("host", "is empty".to_string()));
    }
    check_text(host, MAX_FACT_CHARS, true, &|r| refuse("host", r))
}

impl CloudPreflightRecord {
    /// Check that the record may be stored (spec § Records in the registry,
    /// "Validation"). The error names the field, never its value.
    pub fn validate(&self) -> Result<(), InvalidAccountRecord> {
        let account = checked_account(&self.account)?;
        let refuse = |field: &'static str, reason: String| InvalidAccountRecord {
            account: account.clone(),
            field,
            reason,
        };
        check_host(&self.host, &refuse)?;
        if self.checked_at_ms < 0 {
            return Err(refuse("checked_at_ms", "is negative".to_string()));
        }
        check_text(&self.failed_check, MAX_FACT_CHARS, false, &|r| {
            refuse("failed_check", r)
        })?;
        if self.passed != self.failed_check.is_empty() {
            return Err(refuse(
                "failed_check",
                "must be empty exactly when the preflight passed".to_string(),
            ));
        }
        if self.repos.len() > MAX_PREFLIGHT_REPOS {
            return Err(refuse(
                "repos",
                format!("lists more than {MAX_PREFLIGHT_REPOS}"),
            ));
        }
        for repo in &self.repos {
            if repo.is_empty() {
                return Err(refuse("repos", "holds an empty name".to_string()));
            }
            check_text(repo, MAX_FACT_CHARS, true, &|r| refuse("repos", r))?;
        }
        if self.repos.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(refuse(
                "repos",
                "is not sorted without duplicates".to_string(),
            ));
        }
        if !(self.session_share.is_finite() && (0.0..=1.0).contains(&self.session_share)) {
            return Err(refuse(
                "session_share",
                "is not between 0 and 1".to_string(),
            ));
        }
        check_text(&self.session_share_source, MAX_FACT_CHARS, false, &|r| {
            refuse("session_share_source", r)
        })?;
        if self.checks.len() > MAX_PREFLIGHT_CHECKS {
            return Err(refuse(
                "checks",
                format!("lists more than {MAX_PREFLIGHT_CHECKS}"),
            ));
        }
        for check in &self.checks {
            if check.name.is_empty() {
                return Err(refuse("checks.name", "is empty".to_string()));
            }
            check_text(&check.name, MAX_FACT_CHARS, false, &|r| {
                refuse("checks.name", r)
            })?;
            check_text(&check.detail, MAX_CHECK_DETAIL_CHARS, true, &|r| {
                refuse("checks.detail", r)
            })?;
        }
        Ok(())
    }
}

impl CloudAccountUsageRecord {
    /// Check that the reading may be stored (spec § Records in the registry,
    /// "Validation"). The error names the field, never its value.
    pub fn validate(&self) -> Result<(), InvalidAccountRecord> {
        let account = checked_account(&self.account)?;
        let refuse = |field: &'static str, reason: String| InvalidAccountRecord {
            account: account.clone(),
            field,
            reason,
        };
        check_host(&self.host, &refuse)?;
        if self.observed_at_ms < 0 {
            return Err(refuse("observed_at_ms", "is negative".to_string()));
        }
        if self.source.is_empty() {
            return Err(refuse("source", "is empty".to_string()));
        }
        check_text(&self.source, MAX_FACT_CHARS, true, &|r| refuse("source", r))?;
        for (field, window) in [
            ("five_hour", &self.five_hour),
            ("seven_day", &self.seven_day),
        ] {
            let Some(window) = window else { continue };
            if !(window.utilization.is_finite()
                && (0.0..=MAX_UTILIZATION).contains(&window.utilization))
            {
                return Err(refuse(
                    field,
                    format!("utilization is not between 0 and {MAX_UTILIZATION}"),
                ));
            }
            if window.resets_at_ms.is_some_and(|ms| ms < 0) {
                return Err(refuse(field, "resets_at_ms is negative".to_string()));
            }
            check_text(&window.status, MAX_FACT_CHARS, false, &|r| refuse(field, r))?;
        }
        Ok(())
    }
}

/// A preflight record or a usage reading: what the account-record store and
/// the merge work on.
#[derive(Debug, Clone, PartialEq)]
pub enum CloudAccountRecord {
    /// A preflight result.
    Preflight(CloudPreflightRecord),
    /// A usage reading.
    Usage(CloudAccountUsageRecord),
}

/// The kind of a [`CloudAccountRecord`], as stored (`kind` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloudAccountRecordKind {
    /// `preflight`.
    Preflight,
    /// `usage`.
    Usage,
}

impl CloudAccountRecordKind {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::Usage => "usage",
        }
    }
}

impl CloudAccountRecord {
    /// The record's kind.
    pub fn kind(&self) -> CloudAccountRecordKind {
        match self {
            Self::Preflight(_) => CloudAccountRecordKind::Preflight,
            Self::Usage(_) => CloudAccountRecordKind::Usage,
        }
    }

    /// The record's key: `(account, host)` for a preflight, `(account, "")`
    /// for a usage reading.
    pub fn key(&self) -> (&str, &str) {
        match self {
            Self::Preflight(p) => (&p.account, &p.host),
            Self::Usage(u) => (&u.account, ""),
        }
    }

    /// The record's time: `checked_at_ms` or `observed_at_ms`.
    pub fn at_ms(&self) -> i64 {
        match self {
            Self::Preflight(p) => p.checked_at_ms,
            Self::Usage(u) => u.observed_at_ms,
        }
    }

    /// [`CloudPreflightRecord::validate`] or
    /// [`CloudAccountUsageRecord::validate`].
    pub fn validate(&self) -> Result<(), InvalidAccountRecord> {
        match self {
            Self::Preflight(p) => p.validate(),
            Self::Usage(u) => u.validate(),
        }
    }

    /// The record's canonical JSON: what the store keeps and what breaks a
    /// tie in [`merge_account_record`]. Serializing these plain structs
    /// cannot fail; a failure would be a bug, so it yields an empty string
    /// rather than a panic.
    pub fn canonical_json(&self) -> String {
        match self {
            Self::Preflight(p) => serde_json::to_string(p),
            Self::Usage(u) => serde_json::to_string(u),
        }
        .unwrap_or_default()
    }
}

/// Two copies with different keys or kinds: the merge refuses them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cloud account records of different keys cannot be merged")]
pub struct AccountKeyMismatch;

/// The one merge of two copies of an account record (module docs): the copy
/// with the higher time wins, a tie broken by the greater canonical JSON.
pub fn merge_account_record(
    a: &CloudAccountRecord,
    b: &CloudAccountRecord,
) -> Result<CloudAccountRecord, AccountKeyMismatch> {
    if a.kind() != b.kind() || a.key() != b.key() {
        return Err(AccountKeyMismatch);
    }
    let a_wins = (a.at_ms(), a.canonical_json()) >= (b.at_ms(), b.canonical_json());
    Ok(if a_wins { a.clone() } else { b.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(observed_at_ms: i64, utilization: f64) -> CloudAccountRecord {
        CloudAccountRecord::Usage(CloudAccountUsageRecord {
            account: "zk-example-com".into(),
            host: "h1".into(),
            observed_at_ms,
            source: "session:session_01".into(),
            five_hour: None,
            seven_day: Some(CloudUsageWindow {
                utilization,
                resets_at_ms: Some(1_800_000_000_000),
                status: "allowed".into(),
            }),
        })
    }

    #[test]
    fn labels_are_ref_safe() {
        for good in ["zk-metacraft-labs-com", "a", "0x.y_z", "abc-1"] {
            assert!(is_account_label(good), "{good}");
        }
        for bad in [
            "",
            "Zk",
            "-a",
            "a/b",
            "a..b",
            "a.",
            "a.lock",
            "a b",
            &"x".repeat(65),
        ] {
            assert!(!is_account_label(bad), "{bad}");
        }
    }

    #[test]
    fn merge_is_a_semilattice_join() {
        let records = [
            usage(10, 0.2),
            usage(20, 0.3),
            usage(20, 0.4),
            usage(5, 0.9),
        ];
        for a in &records {
            assert_eq!(merge_account_record(a, a).unwrap(), *a, "idempotent");
            for b in &records {
                let ab = merge_account_record(a, b).unwrap();
                assert_eq!(ab, merge_account_record(b, a).unwrap(), "commutative");
                for c in &records {
                    let left = merge_account_record(&ab, c).unwrap();
                    let bc = merge_account_record(b, c).unwrap();
                    assert_eq!(left, merge_account_record(a, &bc).unwrap(), "associative");
                }
            }
        }
        assert_eq!(
            merge_account_record(&records[0], &records[1]).unwrap(),
            records[1]
        );
    }

    #[test]
    fn different_keys_are_refused() {
        let mut other = usage(10, 0.2);
        if let CloudAccountRecord::Usage(u) = &mut other {
            u.account = "other".into();
        }
        assert!(merge_account_record(&usage(1, 0.1), &other).is_err());
    }

    #[test]
    fn validation_names_the_field_never_the_value() {
        let mut preflight = CloudPreflightRecord {
            account: "zk".into(),
            host: "h".into(),
            checked_at_ms: 1,
            passed: true,
            repos: vec!["github.com/o/a".into(), "github.com/o/b".into()],
            batch_size: 2,
            session_share: 0.003,
            session_share_source: "configured".into(),
            checks: vec![CloudPreflightCheck {
                name: "login".into(),
                status: CloudCheckStatus::Passed,
                detail: "ok".into(),
            }],
            ..Default::default()
        };
        preflight.validate().unwrap();
        preflight.checks[0].detail =
            "token sk-ant-oat01-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
        let err = preflight.validate().unwrap_err();
        assert_eq!(err.field, "checks.detail");
        assert!(!err.to_string().contains("sk-ant"));
        preflight.checks[0].detail = "ok".into();
        preflight.repos.reverse();
        assert_eq!(preflight.validate().unwrap_err().field, "repos");
        preflight.repos.reverse();
        preflight.passed = false;
        assert_eq!(preflight.validate().unwrap_err().field, "failed_check");
        preflight.account = "Bad Label".into();
        assert_eq!(preflight.validate().unwrap_err().account, "(invalid)");

        let CloudAccountRecord::Usage(mut reading) = usage(1, 0.5) else {
            unreachable!()
        };
        reading.validate().unwrap();
        reading.seven_day.as_mut().unwrap().utilization = f64::NAN;
        assert_eq!(reading.validate().unwrap_err().field, "seven_day");
        reading.seven_day.as_mut().unwrap().utilization = 0.5;
        reading.source = String::new();
        assert_eq!(reading.validate().unwrap_err().field, "source");
    }
}
