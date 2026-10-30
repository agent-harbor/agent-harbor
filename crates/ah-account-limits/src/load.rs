// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live load per account across devices (`specs/Vault-Account-Credentials-Operations.md`
//! § Selection and limits per account, decision Q86).
//!
//! The per-account cap (`max-concurrent-per-account`) and the live load of
//! selection count the sessions using an account on **every** device. Each
//! device reports, per account, the number of its **own** live sessions as
//! an account-limits observation of the kind `load`: a workstation's daemon
//! the sessions it launched in local mode, the remote proxy its open capture
//! sessions. A remote-mode session is counted by the proxy only, never by
//! the device that launched it, so no session is counted twice.
//!
//! **How a report travels.** A report is a window row of kind `other` with
//! the scope `load/<reporter>` ([`load_scope`]), unit `sessions`, `used` the
//! number of sessions and `status` `ok`. One scope per reporter keeps the
//! latest report of every device as a row of its own under the merge rule
//! (one latest row per `(account, window_kind, scope)`), so the reports
//! travel through the existing synchronization (AL15-AL17) unchanged: a
//! database, a server or a client that predates Q86 stores, synchronizes and
//! serves the row as it does any `other` window, as AL27 does for the
//! banked-reset row. Every surface that renders windows leaves these rows
//! out ([`is_load_window`]); no availability, held-window or limit rule reads
//! them.
//!
//! **Reading.** A reader takes, per other reporter, its latest report,
//! counts a report older than [`LOAD_EXPIRES_AFTER_MS`] as zero (an offline
//! device or one that stopped reporting), ignores its own reports in favour
//! of its live count, and adds the rest to its own count
//! ([`other_devices_load`]). Load never refuses a session, so a stale or
//! missing report only makes a cap looser or tighter for a while.
//!
//! **Sending.** A reporter sends when an account's count changes (at most
//! once a minute) and every 10 minutes while it is not zero
//! ([`LoadReportSchedule`]).

use std::collections::{BTreeMap, HashMap};

use crate::headers::ObservedAccount;
use crate::model::{
    LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation, WindowStatus,
    WindowValues,
};

/// The scope prefix of a load report row ([`load_scope`]).
pub const LOAD_SCOPE_PREFIX: &str = "load/";

/// The unit of a load report row.
pub const LOAD_UNIT: &str = "sessions";

/// The `source_detail` of a load report row.
pub const LOAD_SOURCE_DETAIL: &str = "live-sessions";

/// The reporter name the remote proxy reports under (`load/proxy`): one
/// proxy serves a deployment, and the server stores its rows under its own
/// `proxy:<registration id>` device.
pub const PROXY_LOAD_REPORTER: &str = "proxy";

/// A report older than this counts as zero sessions (30 minutes).
pub const LOAD_EXPIRES_AFTER_MS: i64 = 30 * 60 * 1000;

/// A reporter repeats a non-zero report this often (10 minutes).
pub const LOAD_REPORT_INTERVAL_MS: i64 = 10 * 60 * 1000;

/// A changed count is reported at most this often (1 minute).
pub const LOAD_REPORT_MIN_INTERVAL_MS: i64 = 60 * 1000;

/// The scope of `reporter`'s load reports.
pub fn load_scope(reporter: &str) -> String {
    format!("{LOAD_SCOPE_PREFIX}{reporter}")
}

/// Whether a window of `kind` and `scope` is a load report row, which no
/// surface renders as a window.
pub fn is_load_window(kind: WindowKind, scope: &str) -> bool {
    kind == WindowKind::Other && scope.starts_with(LOAD_SCOPE_PREFIX)
}

/// [`is_load_window`] for a kind spelled as stored (`"other"`).
pub fn is_load_window_str(kind: &str, scope: &str) -> bool {
    kind == WindowKind::Other.as_str() && scope.starts_with(LOAD_SCOPE_PREFIX)
}

/// The load report of `sessions` live sessions of `account` by `reporter`
/// (its [`load_scope`]), observed by `device_id` at `now_ms`. `source` is
/// where the count comes from: the proxy's capture sessions report as
/// `proxy_header` (the proxy's own source), a workstation's daemon as
/// `agent_output`; the row's scope, not its source, makes it a load report.
pub fn load_observation(
    account: &ObservedAccount,
    reporter: &str,
    sessions: u32,
    source: LimitSource,
    device_id: &str,
    now_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account.account_id.clone(),
            agent: account.agent.clone(),
            limit_provider: account.limit_provider,
            window_kind: WindowKind::Other,
            scope: load_scope(reporter),
            label: None,
            used_percent: None,
            used: Some(f64::from(sessions)),
            limit_value: None,
            unit: Some(LOAD_UNIT.to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: None,
            window_seconds: None,
            observed_at_ms: now_ms,
            source,
            source_detail: Some(LOAD_SOURCE_DETAIL.to_string()),
            device_id: device_id.to_string(),
            observation_id: ObservationId::generate(now_ms),
        },
        observed_at_raw_ms: now_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// One load report as a reader sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadReport {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The reporter (the scope's suffix).
    pub reporter: String,
    /// The device the row was stored under.
    pub device_id: String,
    /// Live sessions.
    pub sessions: u32,
    /// When it was reported (Unix milliseconds).
    pub reported_at_ms: i64,
}

impl LoadReport {
    /// The report a window row is, when it is one (kind `other`, scope
    /// `load/<reporter>`, a whole non-negative count in `used`).
    pub fn of_row(
        account_id: &str,
        kind: &str,
        scope: &str,
        used: Option<f64>,
        observed_at_ms: i64,
        device_id: &str,
    ) -> Option<Self> {
        if !is_load_window_str(kind, scope) {
            return None;
        }
        let reporter = scope.strip_prefix(LOAD_SCOPE_PREFIX)?;
        let used = used?;
        if !used.is_finite() || used < 0.0 || used.fract() != 0.0 || used > f64::from(u32::MAX) {
            return None;
        }
        Some(Self {
            account_id: account_id.to_string(),
            reporter: reporter.to_string(),
            device_id: device_id.to_string(),
            sessions: used as u32,
            reported_at_ms: observed_at_ms,
        })
    }

    /// Whether the report still counts at `now_ms`.
    pub fn is_current(&self, now_ms: i64) -> bool {
        now_ms.saturating_sub(self.reported_at_ms) <= LOAD_EXPIRES_AFTER_MS
    }
}

/// The live sessions of other reporters per account at `now_ms`: per
/// `(account, reporter)` the latest report, a report older than
/// [`LOAD_EXPIRES_AFTER_MS`] counting zero, and every report `is_own`
/// accepts left out (the reader counts its own sessions live).
pub fn other_devices_load<'a>(
    reports: impl IntoIterator<Item = &'a LoadReport>,
    is_own: impl Fn(&LoadReport) -> bool,
    now_ms: i64,
) -> HashMap<String, u32> {
    let mut latest: BTreeMap<(&str, &str), &LoadReport> = BTreeMap::new();
    for report in reports {
        if is_own(report) {
            continue;
        }
        let key = (report.account_id.as_str(), report.reporter.as_str());
        match latest.get(&key) {
            Some(known) if known.reported_at_ms >= report.reported_at_ms => {}
            _ => {
                latest.insert(key, report);
            }
        }
    }
    let mut load = HashMap::new();
    for report in latest.values().filter(|report| report.is_current(now_ms)) {
        *load.entry(report.account_id.clone()).or_insert(0u32) += report.sessions;
    }
    load.retain(|_, sessions| *sessions > 0);
    load
}

/// When a reporter sends its load per account: when the count changes (at
/// most once a minute), and every [`LOAD_REPORT_INTERVAL_MS`] while it is
/// not zero. A count that drops to zero is reported once, so readers stop
/// counting the sessions before the report expires.
#[derive(Debug, Default, Clone)]
pub struct LoadReportSchedule {
    /// Per account: the count last reported and when.
    sent: HashMap<String, (u32, i64)>,
}

impl LoadReportSchedule {
    /// A schedule that has reported nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Of `counts` (every account's live sessions now; an account absent
    /// from it has none), the `(account_id, sessions)` to report at
    /// `now_ms`; they are recorded as sent.
    pub fn due(&mut self, counts: &HashMap<String, u32>, now_ms: i64) -> Vec<(String, u32)> {
        let mut accounts: Vec<String> = counts.keys().cloned().collect();
        for account in self.sent.keys() {
            if !counts.contains_key(account) {
                accounts.push(account.clone());
            }
        }
        accounts.sort();
        accounts.dedup();
        let mut due = Vec::new();
        for account in accounts {
            let count = counts.get(&account).copied().unwrap_or(0);
            let send = match self.sent.get(&account) {
                None => count > 0,
                Some((last, at)) if *last != count => {
                    now_ms.saturating_sub(*at) >= LOAD_REPORT_MIN_INTERVAL_MS
                }
                Some((last, at)) => {
                    *last > 0 && now_ms.saturating_sub(*at) >= LOAD_REPORT_INTERVAL_MS
                }
            };
            if send {
                self.sent.insert(account.clone(), (count, now_ms));
                due.push((account, count));
            }
        }
        // An account reported as zero is forgotten: nothing more is owed.
        self.sent.retain(|_, (count, _)| *count > 0);
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LimitProvider;

    const NOW: i64 = 1_800_000_000_000;
    const MINUTE: i64 = 60_000;

    fn report(account: &str, reporter: &str, sessions: u32, age_minutes: i64) -> LoadReport {
        LoadReport {
            account_id: account.into(),
            reporter: reporter.into(),
            device_id: format!("device-{reporter}"),
            sessions,
            reported_at_ms: NOW - age_minutes * MINUTE,
        }
    }

    /// A reader adds the latest current report of every other reporter; a
    /// report older than 30 minutes counts zero; its own are left out.
    #[test]
    fn other_devices_load_takes_each_reporters_latest_current_report() {
        let reports = [
            report("codex:work", "a", 2, 12),
            report("codex:work", "a", 1, 2),
            report("codex:work", "proxy", 1, 5),
            report("codex:work", "b", 4, 31),
            report("codex:work", "me", 9, 1),
            report("codex:other", "a", 0, 1),
        ];
        let load = other_devices_load(&reports, |r| r.reporter == "me", NOW);
        assert_eq!(load.get("codex:work"), Some(&2), "{load:?}");
        assert_eq!(load.get("codex:other"), None);
        // Exactly at the expiry it still counts; a millisecond after, not.
        let edge = [LoadReport {
            reported_at_ms: NOW - LOAD_EXPIRES_AFTER_MS,
            ..report("codex:work", "b", 3, 0)
        }];
        assert_eq!(
            other_devices_load(&edge, |_| false, NOW).get("codex:work"),
            Some(&3)
        );
        assert!(other_devices_load(&edge, |_| false, NOW + 1).is_empty());
    }

    /// A load observation reads back as the report it carries; rows of
    /// other windows are not reports.
    #[test]
    fn a_load_observation_reads_back_as_its_report() {
        let account = ObservedAccount {
            account_id: "codex:work".into(),
            agent: "codex".into(),
            limit_provider: LimitProvider::OpenAiChatgpt,
        };
        let observation = load_observation(
            &account,
            "proxy",
            3,
            LimitSource::ProxyHeader,
            "proxy:t1",
            NOW,
        );
        let values = &observation.values;
        assert!(is_load_window(values.window_kind, &values.scope));
        let read = LoadReport::of_row(
            &values.account_id,
            values.window_kind.as_str(),
            &values.scope,
            values.used,
            values.observed_at_ms,
            &values.device_id,
        )
        .expect("a report");
        assert_eq!((read.reporter.as_str(), read.sessions), ("proxy", 3));
        assert!(
            LoadReport::of_row("codex:work", "other", "gemini/x", Some(1.0), NOW, "d").is_none()
        );
        assert!(
            LoadReport::of_row("codex:work", "weekly", "load/a", Some(1.0), NOW, "d").is_none()
        );
        assert!(LoadReport::of_row("codex:work", "other", "load/a", Some(1.5), NOW, "d").is_none());
        assert!(!is_load_window(WindowKind::Other, ""));
    }

    /// Sent on a change (at most once a minute), repeated every 10 minutes
    /// while not zero, a drop to zero reported once.
    #[test]
    fn the_schedule_reports_changes_and_repeats_while_not_zero() {
        let mut schedule = LoadReportSchedule::new();
        let counts = |n: u32| HashMap::from([("codex:work".to_string(), n)]);
        assert!(schedule.due(&counts(0), NOW).is_empty(), "nothing to say");
        assert_eq!(
            schedule.due(&counts(2), NOW),
            vec![("codex:work".into(), 2)]
        );
        assert!(
            schedule.due(&counts(2), NOW + MINUTE).is_empty(),
            "unchanged"
        );
        assert!(
            schedule.due(&counts(3), NOW + 30_000).is_empty(),
            "too soon after the last"
        );
        assert_eq!(
            schedule.due(&counts(3), NOW + MINUTE),
            vec![("codex:work".into(), 3)]
        );
        assert!(schedule.due(&counts(3), NOW + 10 * MINUTE).is_empty());
        assert_eq!(
            schedule.due(&counts(3), NOW + 11 * MINUTE),
            vec![("codex:work".into(), 3)],
            "repeated every 10 minutes"
        );
        assert_eq!(
            schedule.due(&HashMap::new(), NOW + 12 * MINUTE),
            vec![("codex:work".into(), 0)],
            "the drop to zero is reported"
        );
        assert!(
            schedule.due(&HashMap::new(), NOW + 40 * MINUTE).is_empty(),
            "once"
        );
    }
}
