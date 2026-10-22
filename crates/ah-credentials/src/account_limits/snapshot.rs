// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-window usage inputs for the readers that used to read the one merged
//! `telemetry.rate_limits` snapshot of `accounts.toml`
//! (`specs/Account-Limits-Dashboard.md` § What happens to the `accounts.toml`
//! snapshot, "Readers move (AL9)").
//!
//! Every such reader now asks a [`LimitSnapshotSource`] for the window it
//! needs, by kind:
//!
//! * the scored selection policy (`crate::selection::score_account`):
//!   `weekly_pressure` and `new_window_bonus` read the account-wide `weekly`
//!   window, `five_hour_risk` reads `rolling_5h` ([`AccountLimits`]);
//! * the M11 capacity planner reads `weekly`, the window a banked reset
//!   resets;
//! * the proxy's cached reset fallback reads the window whose limit holds
//!   longest ([`LimitSnapshotSource::exhausted_window`]);
//! * the session cost report, the highest-limit strategy and
//!   `ah credentials verify --json` read [`AccountLimits::usage_window`].
//!
//! [`RateLimitInfo`] stays the per-window value type, so the scoring code
//! changes only where it chooses which window to read (AL-AREQ8).
//!
//! Two sources exist: [`StoreLimitSnapshots`], the latest rows of the daemon
//! database's account limits store loaded once per decision, and
//! [`InMemoryLimitSnapshots`], seeded window by window, for tests and for
//! callers that already hold per-window values. Lookups are synchronous so
//! the selection policy stays a pure function of its inputs.

use std::collections::HashMap;

use ah_account_limits::{WindowKind, WindowValues, account_id, latest_held_window};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};

use crate::types::{Account, RateLimitInfo};

/// The account-wide windows the selection policy and the M11 planner read,
/// for one account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountLimits {
    /// The account-wide rolling 5-hour window (`rolling_5h`, scope `""`):
    /// the input of `five_hour_risk`.
    pub rolling_5h: Option<RateLimitInfo>,
    /// The account-wide weekly window (`weekly`, scope `""`): the input of
    /// `weekly_pressure`, `new_window_bonus` and the M11 planner.
    pub weekly: Option<RateLimitInfo>,
}

impl AccountLimits {
    /// The window a reader that wants "the account's plan usage" reads: the
    /// weekly window, else the rolling 5-hour window. The session cost
    /// report (`ah session cost`), the highest-limit strategy and
    /// `ah credentials verify --json` read it; the order is fixed here so
    /// they agree.
    pub fn usage_window(&self) -> Option<&RateLimitInfo> {
        self.weekly.as_ref().or(self.rolling_5h.as_ref())
    }
}

/// Where per-window usage values come from.
pub trait LimitSnapshotSource: std::fmt::Debug + Send + Sync {
    /// The latest values of one window of `account_id` (`<agent>:<name>`),
    /// or `None` when nothing observed it.
    fn window(&self, account_id: &str, kind: WindowKind, scope: &str) -> Option<RateLimitInfo>;

    /// The window of `account_id` whose limit holds longest at `now_ms`:
    /// among the windows reported limited with a reset still ahead, the one
    /// with the latest reset. `None` when no window is limited that way.
    fn exhausted_window(&self, account_id: &str, now_ms: i64) -> Option<RateLimitInfo>;

    /// The account-wide windows of `account` that selection reads.
    fn account_limits(&self, account: &Account) -> AccountLimits {
        let id = account_id(account.agent, &account.name);
        AccountLimits {
            rolling_5h: self.window(&id, WindowKind::Rolling5h, ""),
            weekly: self.window(&id, WindowKind::Weekly, ""),
        }
    }
}

/// The latest window rows of the account limits store, loaded once.
#[derive(Debug, Clone, Default)]
pub struct StoreLimitSnapshots {
    by_account: HashMap<String, Vec<WindowValues>>,
}

impl StoreLimitSnapshots {
    /// A source over `windows` (latest rows, any accounts).
    pub fn from_windows(windows: impl IntoIterator<Item = WindowValues>) -> Self {
        let mut by_account: HashMap<String, Vec<WindowValues>> = HashMap::new();
        for window in windows {
            by_account.entry(window.account_id.clone()).or_default().push(window);
        }
        Self { by_account }
    }

    /// The latest rows of every account of `org_id` in `store`.
    pub async fn load(
        store: &ah_local_db::AccountLimitStore<'_>,
        org_id: &str,
    ) -> ah_local_db::Result<Self> {
        let rows = store.latest_windows(org_id, None).await?;
        Ok(Self::from_windows(rows.into_iter().map(|row| row.values)))
    }

    /// The latest rows of one account of `org_id` in `store`.
    pub async fn load_account(
        store: &ah_local_db::AccountLimitStore<'_>,
        org_id: &str,
        account_id: &str,
    ) -> ah_local_db::Result<Self> {
        let rows = store.latest_windows(org_id, Some(account_id)).await?;
        Ok(Self::from_windows(rows.into_iter().map(|row| row.values)))
    }

    /// The latest rows of the default organization in the daemon database
    /// at `path`, or an empty source when the database does not exist yet.
    /// The database is opened (and migrated) for this read only.
    pub async fn load_daemon_database(path: &std::path::Path) -> crate::Result<Self> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let database =
            ah_local_db::Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default())
                .await
                .map_err(|error| store_error(path, &error))?;
        let store = ah_local_db::AccountLimitStore::new(database.pool());
        let snapshots = Self::load(&store, ah_local_db::DEFAULT_TENANT_ID)
            .await
            .map_err(|error| store_error(path, &error));
        database.close().await;
        snapshots
    }

    /// Whether no account has a window.
    pub fn is_empty(&self) -> bool {
        self.by_account.is_empty()
    }

    fn windows_of(&self, account_id: &str) -> &[WindowValues] {
        self.by_account.get(account_id).map(Vec::as_slice).unwrap_or_default()
    }
}

fn store_error(path: &std::path::Path, error: &dyn std::fmt::Display) -> crate::Error {
    crate::Error::Config(format!(
        "read the account limits store in {}: {error}",
        path.display()
    ))
}

impl LimitSnapshotSource for StoreLimitSnapshots {
    fn window(&self, account_id: &str, kind: WindowKind, scope: &str) -> Option<RateLimitInfo> {
        self.windows_of(account_id)
            .iter()
            .find(|window| window.window_kind == kind && window.scope == scope)
            .map(rate_limit_info_from_window)
    }

    fn exhausted_window(&self, account_id: &str, now_ms: i64) -> Option<RateLimitInfo> {
        latest_held_window(self.windows_of(account_id), now_ms).map(rate_limit_info_from_window)
    }
}

/// Per-window values seeded directly: test fixtures, and callers that
/// already hold per-window values.
#[derive(Debug, Clone, Default)]
pub struct InMemoryLimitSnapshots {
    windows: HashMap<(String, WindowKind, String), RateLimitInfo>,
}

impl InMemoryLimitSnapshots {
    /// An empty source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed one window of the account `name` of `agent`.
    pub fn insert(
        &mut self,
        agent: AgentSoftware,
        name: &str,
        kind: WindowKind,
        scope: &str,
        values: RateLimitInfo,
    ) {
        self.windows.insert((account_id(agent, name), kind, scope.to_string()), values);
    }

    /// [`Self::insert`], by value.
    pub fn with_window(
        mut self,
        agent: AgentSoftware,
        name: &str,
        kind: WindowKind,
        values: RateLimitInfo,
    ) -> Self {
        self.insert(agent, name, kind, "", values);
        self
    }
}

impl LimitSnapshotSource for InMemoryLimitSnapshots {
    fn window(&self, account_id: &str, kind: WindowKind, scope: &str) -> Option<RateLimitInfo> {
        self.windows.get(&(account_id.to_string(), kind, scope.to_string())).cloned()
    }

    fn exhausted_window(&self, account_id: &str, now_ms: i64) -> Option<RateLimitInfo> {
        // The same rule as the store: a window whose limit is reached (nothing
        // remaining, or 100 % used) with a reset still ahead holds; the latest
        // such reset wins.
        self.windows
            .iter()
            .filter(|((id, _, _), _)| id == account_id)
            .map(|(_, values)| values)
            .filter(|values| {
                values.requests_remaining == Some(0)
                    || values.usage_percent.is_some_and(|percent| percent >= 100)
            })
            .filter(|values| values.reset_at.is_some_and(|reset| reset.timestamp_millis() > now_ms))
            .max_by_key(|values| values.reset_at)
            .cloned()
    }
}

/// The per-window value of one store row, in the shape the selection policy
/// reads. Counts come from `used` and `limit_value` (whole numbers when the
/// provider gave counts); `usage_percent` is the used share rounded and
/// clamped to 0-100. The store keeps no banked resets (M11), so
/// `available_resets` is zero and `reset_expiries` empty.
pub fn rate_limit_info_from_window(window: &WindowValues) -> RateLimitInfo {
    let count = |value: Option<f64>| {
        value
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|value| value.round() as u64)
    };
    let requests_used = count(window.used);
    let requests_limit = count(window.limit_value);
    let requests_remaining = match (requests_limit, requests_used) {
        (Some(limit), Some(used)) => Some(limit.saturating_sub(used)),
        _ => None,
    };
    RateLimitInfo {
        requests_used,
        requests_limit,
        requests_remaining,
        reset_at: window.reset_at_ms.and_then(DateTime::<Utc>::from_timestamp_millis),
        window_seconds: window.window_seconds.and_then(|seconds| u32::try_from(seconds).ok()),
        observed_at: DateTime::<Utc>::from_timestamp_millis(window.observed_at_ms)
            .unwrap_or_default(),
        usage_percent: window
            .used_percent
            .filter(|percent| percent.is_finite())
            .map(|percent| percent.round().clamp(0.0, 100.0) as u8),
        available_resets: 0,
        reset_expiries: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_account_limits::{LimitProvider, LimitSource, ObservationId, WindowStatus};

    const NOW: i64 = 1_800_000_000_000;
    const MINUTE: i64 = 60_000;

    fn row(kind: WindowKind, scope: &str, status: WindowStatus, reset_in: i64) -> WindowValues {
        WindowValues {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: scope.into(),
            label: None,
            used_percent: Some(97.4),
            used: Some(45.0),
            limit_value: Some(50.0),
            unit: Some("messages".into()),
            status,
            reset_at_ms: Some(NOW + reset_in),
            window_seconds: Some(18_000),
            observed_at_ms: NOW - MINUTE,
            source: LimitSource::ProxyHeader,
            source_detail: None,
            device_id: "dev-a".into(),
            observation_id: ObservationId::derived(NOW, scope.as_bytes()),
        }
    }

    #[test]
    fn store_rows_convert_to_the_selection_shape() {
        let info = rate_limit_info_from_window(&row(
            WindowKind::Rolling5h,
            "",
            WindowStatus::Warning,
            20 * MINUTE,
        ));
        assert_eq!(info.requests_used, Some(45));
        assert_eq!(info.requests_limit, Some(50));
        assert_eq!(info.requests_remaining, Some(5));
        assert_eq!(info.usage_percent, Some(97));
        assert_eq!(info.window_seconds, Some(18_000));
        assert_eq!(
            info.reset_at.map(|at| at.timestamp_millis()),
            Some(NOW + 20 * MINUTE)
        );
        assert_eq!(info.observed_at.timestamp_millis(), NOW - MINUTE);
        assert_eq!(info.available_resets, 0);

        // A percentage-only window has no counts, and an out-of-range share
        // is clamped.
        let percent_only = WindowValues {
            used: None,
            limit_value: None,
            used_percent: Some(130.0),
            ..row(WindowKind::Weekly, "", WindowStatus::Limited, MINUTE)
        };
        let info = rate_limit_info_from_window(&percent_only);
        assert_eq!(info.requests_limit, None);
        assert_eq!(info.requests_remaining, None);
        assert_eq!(info.usage_percent, Some(100));
    }

    #[test]
    fn store_source_reads_the_window_asked_for_and_the_held_one() {
        let five_hour = row(
            WindowKind::Rolling5h,
            "",
            WindowStatus::Limited,
            20 * MINUTE,
        );
        let weekly = row(
            WindowKind::Weekly,
            "",
            WindowStatus::Ok,
            5 * 24 * 60 * MINUTE,
        );
        let opus = row(WindowKind::Weekly, "opus", WindowStatus::Ok, MINUTE);
        let source = StoreLimitSnapshots::from_windows([weekly, five_hour, opus]);
        let account = Account::new("work-a".into(), AgentSoftware::Claude);

        let limits = source.account_limits(&account);
        let reset = |info: Option<&RateLimitInfo>| info.and_then(|info| info.reset_at);
        assert_eq!(
            reset(limits.rolling_5h.as_ref()).map(|at| at.timestamp_millis()),
            Some(NOW + 20 * MINUTE)
        );
        assert_eq!(
            reset(limits.weekly.as_ref()).map(|at| at.timestamp_millis()),
            Some(NOW + 5 * 24 * 60 * MINUTE),
            "the account-wide weekly window, not the opus one"
        );
        assert_eq!(limits.usage_window(), limits.weekly.as_ref());
        assert_eq!(
            source
                .exhausted_window("claude:work-a", NOW)
                .and_then(|info| info.reset_at)
                .map(|at| at.timestamp_millis()),
            Some(NOW + 20 * MINUTE)
        );
        assert_eq!(
            source.exhausted_window("claude:work-a", NOW + 30 * MINUTE),
            None
        );
        assert_eq!(source.exhausted_window("claude:other", NOW), None);
        assert_eq!(
            StoreLimitSnapshots::default().account_limits(&account),
            AccountLimits::default()
        );
    }

    #[test]
    fn in_memory_source_holds_only_a_spent_window_with_a_reset_ahead() {
        let at = |offset: i64| DateTime::<Utc>::from_timestamp_millis(NOW + offset);
        let spent = RateLimitInfo {
            requests_limit: Some(50),
            requests_remaining: Some(0),
            reset_at: at(20 * MINUTE),
            ..RateLimitInfo::default()
        };
        let roomy = RateLimitInfo {
            requests_limit: Some(50),
            requests_remaining: Some(30),
            reset_at: at(60 * MINUTE),
            ..RateLimitInfo::default()
        };
        let source = InMemoryLimitSnapshots::new()
            .with_window(
                AgentSoftware::Claude,
                "work-a",
                WindowKind::Rolling5h,
                spent.clone(),
            )
            .with_window(AgentSoftware::Claude, "work-a", WindowKind::Weekly, roomy);
        assert_eq!(source.exhausted_window("claude:work-a", NOW), Some(spent));
        assert_eq!(
            source.exhausted_window("claude:work-a", NOW + 21 * MINUTE),
            None
        );
    }
}
