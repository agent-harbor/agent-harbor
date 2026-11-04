// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the custodian's unattended sync leaves in the proxy's store for the
//! proxy to read (`specs/Vault-Account-Registry.md` § The custodian syncs
//! unattended, decision Q75; `specs/Vault-Account-Credentials-Operations.md`
//! § Selection and limits per account, decision Q86). The proxy never opens
//! the vault: it reads these files, which carry no secret.
//!
//! - **The limit view** (`account-limits-view.json`, [`LimitView`]): the
//!   merged windows and `load` reports of the accounts the store lists, as
//!   the account-limits sync server had them at the sync's `written_at`. One
//!   writer (the sync), mode `0600`, replaced atomically. The proxy reads it
//!   at each selection: a window it shows limited with a future reset
//!   excludes the account however old the file is (a reset time is a fact
//!   about the provider), while its load reports count only while the file
//!   is fresh (written within [`VIEW_STALE_AFTER`], three missed syncs).
//! - **The sync record** (`custodian-sync.json`, [`CustodianSyncRecord`]):
//!   when the custodian's sync last ran and last succeeded, and how it
//!   unlocked the vault, so `ah health` and `ah servers proxy status` can say
//!   whether the unattended sync runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ah_account_limits::LoadReport;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// The limit view's file name in the store.
pub const LIMIT_VIEW_FILE: &str = "account-limits-view.json";

/// The limit view's `format`.
pub const LIMIT_VIEW_FORMAT: &str = "ah-account-limits-view/v1";

/// The custodian sync record's file name in the store.
pub const CUSTODIAN_SYNC_FILE: &str = "custodian-sync.json";

/// The custodian sync record's `format`.
pub const CUSTODIAN_SYNC_FORMAT: &str = "ah-custodian-sync/v1";

/// The custodian's sync runs every 5 minutes; a view older than three
/// missed syncs is stale.
pub const VIEW_STALE_AFTER: Duration = Duration::minutes(15);

/// The state the proxy reports for its limit view: `limit_view_stale` and
/// `limit_view_missing` are the codes `ah servers proxy status` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitViewState {
    /// Written within [`VIEW_STALE_AFTER`]: its load reports count.
    Fresh,
    /// Older: its load reports are ignored; its limited windows still count.
    Stale,
    /// No (readable) view: the proxy selects on its own book and load.
    Missing,
}

impl LimitViewState {
    /// The code of a state that needs the operator (`None` when fresh).
    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::Fresh => None,
            Self::Stale => Some("limit_view_stale"),
            Self::Missing => Some("limit_view_missing"),
        }
    }
}

/// One merged window of the view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewWindow {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The window's kind, as stored (`rolling_5h`, `weekly`, …).
    pub window_kind: String,
    /// The window's scope (`""` account-wide).
    #[serde(default)]
    pub scope: String,
    /// `ok`, `warning`, `limited` or `unknown`.
    pub status: String,
    /// Used share, 0-100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    /// When the window resets (Unix milliseconds, the server's clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    /// When it was observed (Unix milliseconds, the server's clock).
    pub observed_at_ms: i64,
    /// The device that observed it.
    #[serde(default)]
    pub device_id: String,
}

impl ViewWindow {
    /// Whether the window holds the account back at `now_ms`: limited, with
    /// a reset still to come.
    pub fn limits_at(&self, now_ms: i64) -> bool {
        self.status == "limited" && self.reset_at_ms.is_some_and(|reset| reset > now_ms)
    }
}

/// One `load` report of the view (`ah_account_limits::load`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewLoad {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The reporter (`proxy`, or a device's id).
    pub reporter: String,
    /// The device the server stored it under.
    pub device_id: String,
    /// Live sessions.
    pub sessions: u32,
    /// When it was reported (Unix milliseconds, the server's clock).
    pub reported_at_ms: i64,
}

impl ViewLoad {
    fn report(&self) -> LoadReport {
        LoadReport {
            account_id: self.account_id.clone(),
            reporter: self.reporter.clone(),
            device_id: self.device_id.clone(),
            sessions: self.sessions,
            reported_at_ms: self.reported_at_ms,
        }
    }
}

impl From<&LoadReport> for ViewLoad {
    fn from(report: &LoadReport) -> Self {
        Self {
            account_id: report.account_id.clone(),
            reporter: report.reporter.clone(),
            device_id: report.device_id.clone(),
            sessions: report.sessions,
            reported_at_ms: report.reported_at_ms,
        }
    }
}

/// The limit view (module documentation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitView {
    /// [`LIMIT_VIEW_FORMAT`].
    pub format: String,
    /// When the sync pulled what it holds.
    pub written_at: DateTime<Utc>,
    /// The merged windows of the store's accounts (load rows excluded).
    #[serde(default)]
    pub windows: Vec<ViewWindow>,
    /// The `load` reports of the store's accounts.
    #[serde(default)]
    pub load: Vec<ViewLoad>,
}

impl LimitView {
    /// An empty view written at `written_at`.
    pub fn new(written_at: DateTime<Utc>) -> Self {
        Self {
            format: LIMIT_VIEW_FORMAT.to_string(),
            written_at,
            windows: Vec::new(),
            load: Vec::new(),
        }
    }

    /// Whether the view is fresh at `now`.
    pub fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        now.signed_duration_since(self.written_at) <= VIEW_STALE_AFTER
    }

    /// The windows of `account_id` that hold it back at `now_ms`, whatever
    /// the view's age.
    pub fn limiting_windows<'a>(
        &'a self,
        account_id: &'a str,
        now_ms: i64,
    ) -> impl Iterator<Item = &'a ViewWindow> + 'a {
        self.windows
            .iter()
            .filter(move |window| window.account_id == account_id && window.limits_at(now_ms))
    }

    /// The other reporters' live sessions per account at `now`, when the view
    /// is fresh (empty otherwise): their latest current reports, without
    /// those `is_own` accepts (`ah_account_limits::other_devices_load`).
    pub fn other_load(
        &self,
        now: DateTime<Utc>,
        is_own: impl Fn(&LoadReport) -> bool,
    ) -> HashMap<String, u32> {
        if !self.is_fresh(now) {
            return HashMap::new();
        }
        let reports: Vec<LoadReport> = self.load.iter().map(ViewLoad::report).collect();
        ah_account_limits::other_devices_load(&reports, is_own, now.timestamp_millis())
    }
}

/// The view's path in the store `credentials_dir`.
pub fn limit_view_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(LIMIT_VIEW_FILE)
}

/// Read the view of `credentials_dir` and its state at `now`. A file that
/// does not parse, or has another format, is missing.
pub fn read_limit_view(
    credentials_dir: &Path,
    now: DateTime<Utc>,
) -> (Option<LimitView>, LimitViewState) {
    let view = std::fs::read(limit_view_path(credentials_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<LimitView>(&bytes).ok())
        .filter(|view| view.format == LIMIT_VIEW_FORMAT);
    let state = match &view {
        None => LimitViewState::Missing,
        Some(view) if view.is_fresh(now) => LimitViewState::Fresh,
        Some(_) => LimitViewState::Stale,
    };
    (view, state)
}

/// Write `view` into `credentials_dir` (mode `0600`, replaced atomically).
pub async fn write_limit_view(credentials_dir: &Path, view: &LimitView) -> crate::Result<()> {
    crate::storage::atomic_write_private_file(
        &limit_view_path(credentials_dir),
        &serde_json::to_vec_pretty(view)?,
    )
    .await
}

/// What the custodian's last sync did (module documentation). No secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustodianSyncRecord {
    /// [`CUSTODIAN_SYNC_FORMAT`].
    pub format: String,
    /// When a sync last started.
    pub last_attempt_at: DateTime<Utc>,
    /// When a sync last completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<DateTime<Utc>>,
    /// How the vault was unlocked by the last sync (`passphrase`,
    /// `systemd-credential`, `os-keychain`), when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlocked_with: Option<String>,
    /// Why the last sync failed, as a short code-like reason; `None` after a
    /// success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Whether the last sync wrote the limit view, and if not, why
    /// (`no_sync_server`, `sync_server_unreachable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_view: Option<String>,
}

/// The sync record's path in the store `credentials_dir`.
pub fn custodian_sync_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(CUSTODIAN_SYNC_FILE)
}

/// Read the sync record of `credentials_dir`.
pub fn read_custodian_sync(credentials_dir: &Path) -> Option<CustodianSyncRecord> {
    std::fs::read(custodian_sync_path(credentials_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CustodianSyncRecord>(&bytes).ok())
        .filter(|record| record.format == CUSTODIAN_SYNC_FORMAT)
}

/// Write the sync record into `credentials_dir` (mode `0600`, atomic).
pub async fn write_custodian_sync(
    credentials_dir: &Path,
    record: &CustodianSyncRecord,
) -> crate::Result<()> {
    crate::storage::atomic_write_private_file(
        &custodian_sync_path(credentials_dir),
        &serde_json::to_vec_pretty(record)?,
    )
    .await
}

/// The custodian's sync runs every 5 minutes: a last success older than
/// three missed runs means the unattended sync is not running.
pub const CUSTODIAN_SYNC_STALE_AFTER: Duration = Duration::minutes(15);

/// The health of the custodian's unattended sync at `now`, as reported:
/// `ok`, `stale` (no success within [`CUSTODIAN_SYNC_STALE_AFTER`]),
/// `failing` (the last run failed) or `never` (no record).
pub fn custodian_sync_state(
    record: Option<&CustodianSyncRecord>,
    now: DateTime<Utc>,
) -> &'static str {
    let Some(record) = record else {
        return "never";
    };
    let recent = record
        .last_success_at
        .is_some_and(|at| now.signed_duration_since(at) <= CUSTODIAN_SYNC_STALE_AFTER);
    match (recent, record.last_error.is_some()) {
        (true, false) => "ok",
        (_, true) if record.last_success_at < Some(record.last_attempt_at) => "failing",
        (false, _) => "stale",
        (true, true) => "ok",
    }
}

/// What the proxy's store says about the custodian's unattended sync and
/// the limit view (decisions Q75 and Q86), for `ah health`, and for the
/// proxy's registration, which `ah servers proxy status` shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustodianHealth {
    /// The limit view's state.
    pub limit_view: LimitViewState,
    /// When the view was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_view_written_at: Option<DateTime<Utc>>,
    /// What the last sync did with the view (`written`, `no_sync_server`,
    /// `sync_server_unreachable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_view_note: Option<String>,
    /// [`custodian_sync_state`].
    pub custodian_sync: String,
    /// When the custodian's sync last succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custodian_sync_succeeded_at: Option<DateTime<Utc>>,
    /// Why the last run failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl CustodianHealth {
    /// Whether the operator needs to act: the sync does not run, or the
    /// proxy's view is stale or missing although a sync server is set.
    pub fn needs_attention(&self) -> bool {
        self.custodian_sync != "ok"
            || (self.limit_view != LimitViewState::Fresh
                && self.limit_view_note.as_deref() != Some("no_sync_server"))
    }
}

/// The [`CustodianHealth`] of the store `dir` at `now`, read from its files.
pub fn custodian_health(dir: &Path, now: DateTime<Utc>) -> CustodianHealth {
    let (view, state) = read_limit_view(dir, now);
    let record = read_custodian_sync(dir);
    CustodianHealth {
        limit_view: state,
        limit_view_written_at: view.map(|view| view.written_at),
        limit_view_note: record.as_ref().and_then(|record| record.limit_view.clone()),
        custodian_sync: custodian_sync_state(record.as_ref(), now).to_string(),
        custodian_sync_succeeded_at: record.as_ref().and_then(|record| record.last_success_at),
        last_error: record.and_then(|record| record.last_error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000, 0).expect("time")
            + Duration::minutes(minutes)
    }

    fn window(account: &str, status: &str, reset_in_minutes: Option<i64>) -> ViewWindow {
        ViewWindow {
            account_id: account.into(),
            window_kind: "rolling_5h".into(),
            scope: String::new(),
            status: status.into(),
            used_percent: Some(100.0),
            reset_at_ms: reset_in_minutes.map(|m| at(m).timestamp_millis()),
            observed_at_ms: at(-120).timestamp_millis(),
            device_id: "device-a".into(),
        }
    }

    /// A limited window with a future reset excludes the account however
    /// old the view is; one whose reset passed, or that is not limited, does
    /// not. Load counts only while the view is fresh.
    #[tokio::test]
    async fn limited_windows_hold_however_old_and_load_only_while_fresh() {
        let _log = TestLog::new("limit_view_limited_and_fresh_load");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = LimitView::new(at(0));
        view.windows = vec![
            window("codex:a", "limited", Some(60)),
            window("codex:b", "limited", Some(-1)),
            window("codex:c", "warning", Some(60)),
        ];
        view.load = vec![ViewLoad {
            account_id: "codex:a".into(),
            reporter: "device-a".into(),
            device_id: "device-a".into(),
            sessions: 2,
            reported_at_ms: at(-5).timestamp_millis(),
        }];
        write_limit_view(dir.path(), &view).await.expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(limit_view_path(dir.path())).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let (read, state) = read_limit_view(dir.path(), at(10));
        let read = read.expect("present");
        assert_eq!(state, LimitViewState::Fresh);
        let now_ms = at(10).timestamp_millis();
        assert_eq!(read.limiting_windows("codex:a", now_ms).count(), 1);
        assert_eq!(read.limiting_windows("codex:b", now_ms).count(), 0);
        assert_eq!(read.limiting_windows("codex:c", now_ms).count(), 0);
        assert_eq!(read.other_load(at(10), |_| false).get("codex:a"), Some(&2));

        // Twenty minutes later: stale; the limited window still holds, the
        // load no longer counts.
        let (read, state) = read_limit_view(dir.path(), at(20));
        let read = read.expect("present");
        assert_eq!(state, LimitViewState::Stale);
        assert_eq!(state.code(), Some("limit_view_stale"));
        assert_eq!(
            read.limiting_windows("codex:a", at(20).timestamp_millis()).count(),
            1
        );
        assert!(read.other_load(at(20), |_| false).is_empty());

        std::fs::write(limit_view_path(dir.path()), b"not json").expect("garble");
        assert_eq!(
            read_limit_view(dir.path(), at(20)).1,
            LimitViewState::Missing
        );
    }

    #[test]
    fn the_custodian_sync_state_tells_running_from_stopped() {
        let _log = TestLog::new("custodian_sync_state");
        let record = |success: Option<i64>, attempt: i64, error: bool| CustodianSyncRecord {
            format: CUSTODIAN_SYNC_FORMAT.into(),
            last_attempt_at: at(attempt),
            last_success_at: success.map(at),
            unlocked_with: None,
            last_error: error.then(|| "unlock_failed".to_string()),
            limit_view: None,
        };
        assert_eq!(custodian_sync_state(None, at(0)), "never");
        assert_eq!(
            custodian_sync_state(Some(&record(Some(0), 0, false)), at(5)),
            "ok"
        );
        assert_eq!(
            custodian_sync_state(Some(&record(Some(0), 0, false)), at(16)),
            "stale"
        );
        assert_eq!(
            custodian_sync_state(Some(&record(Some(0), 5, true)), at(6)),
            "failing"
        );
        assert_eq!(
            custodian_sync_state(Some(&record(None, 5, true)), at(6)),
            "failing"
        );
    }
}
