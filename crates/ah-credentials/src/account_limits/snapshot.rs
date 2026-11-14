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
//!   window, `five_hour_risk` reads `rolling_5h` ([`AccountLimits`]) unless
//!   the account's 5-hour limit is `absent` (rule AL48-SEL of
//!   `specs/Credentials-Management.md`, milestone AL52), when that row is
//!   superseded and read by nothing;
//! * the M11 capacity planner reads `weekly`, the window a banked reset
//!   resets;
//! * the proxy's cached reset fallback reads the window whose limit holds
//!   longest ([`LimitSnapshotSource::exhausted_window`]);
//! * the session cost report, the highest-limit strategy and
//!   `ah credentials verify --json` read [`AccountLimits::usage_window`];
//! * the cache-warmth estimate (`specs/Inbox-Prioritization.md` § Surface
//!   identification) reads the `overage` window through
//!   [`LimitSnapshotSource::draws_on_usage_credits`].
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

use ah_account_limits::{
    FiveHourLimitState, FiveHourMarker, FiveHourReading, FiveHourSignal, WindowKind, WindowStatus,
    WindowValues, account_id, five_hour_limit_state, latest_held_window,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};

use crate::types::{Account, RateLimitInfo};

/// The account-wide windows the selection policy and the M11 planner read,
/// for one account.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountLimits {
    /// The account-wide rolling 5-hour window (`rolling_5h`, scope `""`):
    /// the input of `five_hour_risk`.
    pub rolling_5h: Option<RateLimitInfo>,
    /// The account-wide weekly window (`weekly`, scope `""`): the input of
    /// `weekly_pressure`, `new_window_bonus` and the M11 planner.
    pub weekly: Option<RateLimitInfo>,
    /// The account's plan window at its limit whose reset is latest, of any
    /// window kind and scope and however old the reading
    /// ([`LimitSnapshotSource::exhausted_window`] read without a clock), or
    /// `None` when no window was reported at its limit with a reset time.
    /// [`Self::limited_until`] reads it against a clock: selection never
    /// chooses an account it holds while another candidate is free
    /// (`specs/Credentials-Management.md` § Multi-Account Selection Policy,
    /// "Accounts known to be at a limit"; fleet bug FC10).
    pub limit_reached: Option<RateLimitInfo>,
    /// [`Self::limit_reached`] with the account-wide `rolling_5h` row left
    /// out: the held window [`Self::limited_until`] reads when that row is
    /// superseded ([`FiveHourLimitState::Absent`], rule AL48-SEL of
    /// `specs/Credentials-Management.md`, milestone AL52). A held weekly
    /// window, or any other held window, is still in it.
    pub limit_reached_beyond_five_hour: Option<RateLimitInfo>,
    /// The account's 5-hour limit, `present`, `absent` or `unknown`, derived
    /// by `ah_account_limits::five_hour_limit_state` from the stored
    /// 5-hour-limit markers and the account-wide `rolling_5h` row, the same
    /// derivation the account-limits REST server serves
    /// ([`LimitSnapshotSource::five_hour_limit`]). Defaults to `unknown`,
    /// which every reader reads exactly as before AL48; only `absent`
    /// changes what selection reads (AL48-SEL, clause 4).
    pub five_hour_limit: FiveHourLimitState,
}

impl Default for AccountLimits {
    fn default() -> Self {
        Self {
            rolling_5h: None,
            weekly: None,
            limit_reached: None,
            limit_reached_beyond_five_hour: None,
            five_hour_limit: FiveHourLimitState::Unknown,
        }
    }
}

impl AccountLimits {
    /// Whether the account-wide `rolling_5h` row is superseded: the 5-hour
    /// limit is `absent`, so no selection term reads the row (AL48-SEL,
    /// clause 4). `present` and `unknown` are not (clause 5).
    pub fn five_hour_superseded(&self) -> bool {
        self.five_hour_limit == FiveHourLimitState::Absent
    }

    /// The rolling 5-hour window as selection reads it: [`Self::rolling_5h`],
    /// or `None` when that row is superseded ([`Self::five_hour_superseded`]).
    /// `None` here is not "no telemetry" for an absent account: the caller
    /// asks [`Self::five_hour_superseded`] to tell the two apart, because an
    /// absent limit has no 5-hour term at all.
    pub fn five_hour_window(&self) -> Option<&RateLimitInfo> {
        if self.five_hour_superseded() {
            None
        } else {
            self.rolling_5h.as_ref()
        }
    }

    /// Until when the account is known to be at a limit at `now`: the reset
    /// of [`Self::limit_reached`] while it is still ahead, else `None`. A
    /// held limit does not age (`ah_account_limits::classify_freshness`
    /// checks `Held` before staleness, decision Q86's freshness budget does
    /// not apply to it), so a reading of any age counts; a limit whose reset
    /// has passed holds nothing (the window rolled over).
    ///
    /// When the 5-hour limit is `absent` the superseded `rolling_5h` row is
    /// no held limit (AL48-SEL, clause 4), so
    /// [`Self::limit_reached_beyond_five_hour`] is read instead: a held
    /// weekly window still holds the account.
    pub fn limited_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let held = if self.five_hour_superseded() {
            self.limit_reached_beyond_five_hour.as_ref()
        } else {
            self.limit_reached.as_ref()
        };
        held.and_then(|window| window.reset_at).filter(|reset_at| *reset_at > now)
    }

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

    /// [`Self::exhausted_window`] with the account-wide `rolling_5h` window
    /// left out: what holds the account when its 5-hour limit is absent and
    /// that row is superseded (AL48-SEL; [`AccountLimits::limited_until`]).
    fn exhausted_window_beyond_five_hour(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Option<RateLimitInfo>;

    /// The 5-hour limit of `account_id` (milestone AL52). This default knows
    /// nothing, which is `unknown`: read exactly as before AL48.
    fn five_hour_limit(&self, account_id: &str) -> FiveHourLimitState {
        let _ = account_id;
        FiveHourLimitState::Unknown
    }

    /// Whether `account_id` draws on usage credits (Anthropic "extra usage",
    /// the `overage` window) at `now_ms`, or `None` when its `overage` window
    /// was never observed, so nothing says either way.
    ///
    /// The rule is Claude Code's own (2.1.300 bundle, the quota status it
    /// derives from every response): `isUsingOverage` is
    /// `anthropic-ratelimit-unified-status == "rejected"` and
    /// `anthropic-ratelimit-unified-overage-status` in `allowed` /
    /// `allowed_warning`. Here: a plan window holds ([`Self::exhausted_window`],
    /// the same rule the proxy's reset fallback reads) while the `overage`
    /// window itself does not. Claude Code drops its main conversation to the
    /// five-minute cache lifetime in exactly that state
    /// (<https://code.claude.com/docs/en/prompt-caching>), which is why the
    /// warmth estimate reads it.
    ///
    /// This default reads the [`RateLimitInfo`] values: the `overage` window
    /// is spent by the [`InMemoryLimitSnapshots::exhausted_window`] rule
    /// (nothing remaining, or 100 % used, with a reset ahead), so a source
    /// whose `exhausted_window` applies that rule never returns the `overage`
    /// window as the held one here. [`StoreLimitSnapshots`] overrides it to
    /// read the stored statuses. The two can disagree in two cases: an
    /// `overage` `rejected` that carries no share (open here, held in the
    /// store), and an `other` window such as `slow-budget` at 100 % with a
    /// reset ahead (a spent plan here; the store records its status as
    /// `unknown`, which holds nothing, since a spent lower-priority allowance
    /// refuses no request).
    fn draws_on_usage_credits(&self, account_id: &str, now_ms: i64) -> Option<bool> {
        let overage = self.window(account_id, WindowKind::Overage, "")?;
        Some(!info_holds(&overage, now_ms) && self.exhausted_window(account_id, now_ms).is_some())
    }

    /// The account-wide windows of `account` that selection reads.
    fn account_limits(&self, account: &Account) -> AccountLimits {
        let id = account_id(account.agent, &account.name);
        AccountLimits {
            rolling_5h: self.window(&id, WindowKind::Rolling5h, ""),
            weekly: self.window(&id, WindowKind::Weekly, ""),
            // Read without a clock: `i64::MIN` makes every window at its
            // limit with a reset time "held", and the latest reset among them
            // is the one `limited_until` compares with the caller's `now`
            // (held at `now` exactly when that latest reset is still ahead),
            // so the selection policy stays a pure function of its `now`.
            limit_reached: self.exhausted_window(&id, i64::MIN),
            limit_reached_beyond_five_hour: self.exhausted_window_beyond_five_hour(&id, i64::MIN),
            five_hour_limit: self.five_hour_limit(&id),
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
            // A `load` report (decision Q86) is no window of the account.
            if ah_account_limits::is_load_window(window.window_kind, &window.scope) {
                continue;
            }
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

    fn exhausted_window_beyond_five_hour(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Option<RateLimitInfo> {
        let others: Vec<WindowValues> = self
            .windows_of(account_id)
            .iter()
            .filter(|window| !is_account_wide_five_hour(window.window_kind, &window.scope))
            .cloned()
            .collect();
        latest_held_window(&others, now_ms).map(rate_limit_info_from_window)
    }

    /// `ah_account_limits::five_hour_limit_state` over the account's latest
    /// `api` and `page` markers and its account-wide `rolling_5h` row, with
    /// that row's source (a header reading cannot flip an absent verdict
    /// back unless it is limited): the derivation the REST server's account
    /// view applies (`ah-rest-server` `handlers/account_limits.rs`,
    /// `five_hour_limit`), so selection and every surface agree.
    fn five_hour_limit(&self, account_id: &str) -> FiveHourLimitState {
        let windows = self.windows_of(account_id);
        let marker = |signal: FiveHourSignal| {
            windows
                .iter()
                .filter_map(|window| {
                    FiveHourMarker::of_row(
                        window.window_kind,
                        &window.scope,
                        window.label.as_deref(),
                        window.observed_at_ms,
                    )
                })
                .filter(|(of, _)| *of == signal)
                .map(|(_, marker)| marker)
                .max_by_key(|marker| marker.observed_at_ms)
        };
        let five_hour_window = windows
            .iter()
            .find(|window| is_account_wide_five_hour(window.window_kind, &window.scope))
            .map(FiveHourReading::of_values);
        five_hour_limit_state(
            marker(FiveHourSignal::UsageApi),
            marker(FiveHourSignal::UsagePage),
            five_hour_window,
        )
        .state
    }

    fn draws_on_usage_credits(&self, account_id: &str, now_ms: i64) -> Option<bool> {
        let windows = self.windows_of(account_id);
        let is_overage = |window: &WindowValues| {
            window.window_kind == WindowKind::Overage && window.scope.is_empty()
        };
        let overage = windows.iter().find(|window| is_overage(window))?;
        // Claude Code's `overageStatus` in `allowed` / `allowed_warning`: the
        // header table stores those as `ok` / `warning`; `limited` is
        // `rejected`, and `unknown` (a rolled-over or unstated window) is no
        // evidence that credits are being drawn.
        let overage_open = matches!(overage.status, WindowStatus::Ok | WindowStatus::Warning);
        // The plan side: any other window held by the reset-fallback rule.
        let plan: Vec<WindowValues> =
            windows.iter().filter(|window| !is_overage(window)).cloned().collect();
        Some(overage_open && latest_held_window(&plan, now_ms).is_some())
    }
}

/// Per-window values seeded directly: test fixtures, and callers that
/// already hold per-window values.
#[derive(Debug, Clone, Default)]
pub struct InMemoryLimitSnapshots {
    windows: HashMap<(String, WindowKind, String), RateLimitInfo>,
    /// Seeded 5-hour limits by account id; an account not here is `unknown`.
    five_hour_limits: HashMap<String, FiveHourLimitState>,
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

    /// Seed the 5-hour limit of the account `name` of `agent` (milestone
    /// AL52). An account never seeded is `unknown`.
    pub fn with_five_hour_limit(
        mut self,
        agent: AgentSoftware,
        name: &str,
        state: FiveHourLimitState,
    ) -> Self {
        self.five_hour_limits.insert(account_id(agent, name), state);
        self
    }

    /// The latest reset among `account_id`'s windows that `keep` admits and
    /// that hold at `now_ms` ([`info_holds`]).
    fn latest_held(
        &self,
        account_id: &str,
        now_ms: i64,
        keep: impl Fn(WindowKind, &str) -> bool,
    ) -> Option<RateLimitInfo> {
        self.windows
            .iter()
            .filter(|((id, kind, scope), _)| id == account_id && keep(*kind, scope))
            .map(|(_, values)| values)
            .filter(|values| info_holds(values, now_ms))
            .max_by_key(|values| values.reset_at)
            .cloned()
    }
}

impl LimitSnapshotSource for InMemoryLimitSnapshots {
    fn window(&self, account_id: &str, kind: WindowKind, scope: &str) -> Option<RateLimitInfo> {
        self.windows.get(&(account_id.to_string(), kind, scope.to_string())).cloned()
    }

    fn exhausted_window(&self, account_id: &str, now_ms: i64) -> Option<RateLimitInfo> {
        // The latest reset among the windows that hold ([`info_holds`]).
        self.latest_held(account_id, now_ms, |_, _| true)
    }

    fn exhausted_window_beyond_five_hour(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Option<RateLimitInfo> {
        self.latest_held(account_id, now_ms, |kind, scope| {
            !is_account_wide_five_hour(kind, scope)
        })
    }

    fn five_hour_limit(&self, account_id: &str) -> FiveHourLimitState {
        self.five_hour_limits
            .get(account_id)
            .copied()
            .unwrap_or(FiveHourLimitState::Unknown)
    }
}

/// Whether a window of `kind` and `scope` is the account-wide `rolling_5h`
/// row: the one an `absent` 5-hour limit supersedes.
fn is_account_wide_five_hour(kind: WindowKind, scope: &str) -> bool {
    kind == WindowKind::Rolling5h && scope.is_empty()
}

/// Whether a per-window value holds at `now_ms`, the store's rule read from
/// a [`RateLimitInfo`]: its limit is reached (nothing remaining, or 100 %
/// used) and its reset is still ahead.
fn info_holds(values: &RateLimitInfo, now_ms: i64) -> bool {
    let reached = values.requests_remaining == Some(0)
        || values.usage_percent.is_some_and(|percent| percent >= 100);
    reached && values.reset_at.is_some_and(|reset| reset.timestamp_millis() > now_ms)
}

/// The per-window value of one store row, in the shape the selection policy
/// reads. Counts come from `used` and `limit_value` (whole numbers when the
/// provider gave counts); `usage_percent` is the used share rounded and
/// clamped to 0-100. The store's banked-reset row (milestone AL27) is a
/// display fact, not a selection input (AL-AREQ8; `MAS-INV26` counts banked
/// supply only once a claim is reachable without a human), so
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

    /// AL27 negative control (AL-AREQ8, `MAS-INV26`): a banked-reset row in
    /// the store changes nothing selection reads. It is no account-wide
    /// window, no held window, and no reset the M11 planner may spend.
    #[test]
    fn test_al27_a_banked_reset_row_is_not_a_selection_input() {
        let banked = WindowValues {
            used_percent: None,
            used: None,
            limit_value: Some(3.0),
            unit: Some(ah_account_limits::RESET_CREDITS_UNIT.into()),
            reset_at_ms: None,
            window_seconds: None,
            ..row(
                WindowKind::Credits,
                ah_account_limits::RESET_CREDITS_SCOPE,
                WindowStatus::Ok,
                0,
            )
        };
        assert_eq!(rate_limit_info_from_window(&banked).available_resets, 0);
        let source = StoreLimitSnapshots::from_windows([banked]);
        let account = Account::new("work-a".into(), AgentSoftware::Claude);
        assert_eq!(source.account_limits(&account), AccountLimits::default());
        assert_eq!(
            source.window("claude:work-a", WindowKind::Credits, ""),
            None
        );
        assert_eq!(source.exhausted_window("claude:work-a", NOW), None);
    }

    /// Response headers in the shape a Claude subscription returns them, as
    /// the proxy records them: parsed by the one header table, stored as
    /// observations of `claude:work-a` at `NOW`.
    fn recorded(headers: &[(&str, String)]) -> Vec<WindowValues> {
        let account = ah_account_limits::ObservedAccount {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
        };
        ah_account_limits::parse_limit_headers(
            LimitProvider::Anthropic,
            headers.iter().map(|(name, value)| (*name, value.as_str())),
            NOW,
        )
        .into_iter()
        .map(|window| window.into_observation(&account, "dev-a", NOW).values)
        .collect()
    }

    /// Claude Code's `isUsingOverage` (unified status `rejected`, overage
    /// status `allowed` or `allowed_warning`) read from recorded headers,
    /// through both sources: drawing on credits while the 5-hour window is
    /// rejected and the overage window allows, not when the overage window
    /// rejects too or the plan window allows, and unknown without an overage
    /// window.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#surface-identification
    #[test]
    fn test_draws_on_usage_credits_from_the_overage_window() {
        let secs = |offset_ms: i64| ((NOW + offset_ms) / 1000).to_string();
        let five_hour_reset = secs(90 * MINUTE);
        let overage_reset = secs(20 * 24 * 60 * MINUTE);
        let headers = |plan_status: &str, plan_utilization: &str, overage_status: &str| {
            vec![
                (
                    "anthropic-ratelimit-unified-status",
                    plan_status.to_string(),
                ),
                ("anthropic-ratelimit-unified-reset", five_hour_reset.clone()),
                (
                    "anthropic-ratelimit-unified-representative-claim",
                    "five_hour".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-status",
                    plan_status.to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    plan_utilization.to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    five_hour_reset.clone(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-status",
                    "allowed".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    "0.41".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-overage-status",
                    overage_status.to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-overage-reset",
                    overage_reset.clone(),
                ),
            ]
        };
        let store =
            |headers: &[(&str, String)]| StoreLimitSnapshots::from_windows(recorded(headers));
        // The same rows as `RateLimitInfo`s, the shape every other reader of
        // a window gets.
        let in_memory = |headers: &[(&str, String)]| {
            let mut source = InMemoryLimitSnapshots::new();
            for window in recorded(headers) {
                source.insert(
                    AgentSoftware::Claude,
                    "work-a",
                    window.window_kind,
                    &window.scope,
                    rate_limit_info_from_window(&window),
                );
            }
            source
        };
        let both = |headers: &[(&str, String)], now_ms: i64| {
            (
                store(headers).draws_on_usage_credits("claude:work-a", now_ms),
                in_memory(headers).draws_on_usage_credits("claude:work-a", now_ms),
            )
        };

        let on_credits = headers("rejected", "1.0", "allowed");
        assert_eq!(both(&on_credits, NOW), (Some(true), Some(true)));
        let near_the_credit_limit = headers("rejected", "1.0", "allowed_warning");
        assert_eq!(both(&near_the_credit_limit, NOW), (Some(true), Some(true)));
        // Past the 5-hour reset the plan allows again.
        assert_eq!(
            both(&on_credits, NOW + 91 * MINUTE),
            (Some(false), Some(false))
        );
        // Within plan, with credits enabled.
        let within_plan = headers("allowed", "0.62", "allowed");
        assert_eq!(both(&within_plan, NOW), (Some(false), Some(false)));
        // The plan is spent and so are the credits (or none are enabled):
        // requests are refused, nothing is drawn. A provider `rejected` with
        // no share is a stored status the `RateLimitInfo` shape does not
        // carry, so only the store reads it; with a share both do.
        let refused = headers("rejected", "1.0", "rejected");
        assert_eq!(
            store(&refused).draws_on_usage_credits("claude:work-a", NOW),
            Some(false)
        );
        let mut refused_with_share = refused.clone();
        refused_with_share.push((
            "anthropic-ratelimit-unified-overage-utilization",
            "1.0".to_string(),
        ));
        assert_eq!(both(&refused_with_share, NOW), (Some(false), Some(false)));
        // No overage window observed: nothing says either way.
        let no_overage: Vec<_> = on_credits
            .iter()
            .filter(|(name, _)| !name.contains("-overage-"))
            .cloned()
            .collect();
        assert_eq!(both(&no_overage, NOW), (None, None));
        assert_eq!(
            store(&on_credits).draws_on_usage_credits("claude:other", NOW),
            None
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
