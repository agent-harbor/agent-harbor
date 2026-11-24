// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's runway segment and the account popup's rows
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ7, § Account popup;
//! `specs/Account-Limits-Dashboard.md` AL-AREQ13).
//!
//! The viewer renders what the hub serves and works out nothing of its own: the
//! fleet-wide burn rate and the runway of each window arrive as the `runway` of
//! each account of `GET /api/v1/account-limits`
//! ([`ah_rest_api_contract::AccountRunways`], computed by
//! `ah_account_limits::runways_with`), the alternates and their headroom as
//! `GET /api/v1/account-picker` serves them. This module only reads the served
//! values, words them, and counts the time left to an absolute instant the hub
//! named against the viewer's clock.
//!
//! The session's account is the one that served its latest request: the
//! usage ledger's records name it (`SessionUsage::current_account`), so the
//! segment follows an automatic or operator switch with the next request.
//!
//! ## Requests
//!
//! [`AccountModel::poll`] asks the source for the account limits at most once
//! every [`POLL_INTERVAL`] while a source is attached and the session has a
//! known account, so the segment is on the row without the popup being open.
//! [`AccountModel::open`] (the popup opened) asks again at once and then asks
//! for the alternates of the account's agent, on one task. A request that
//! fails keeps the last answer the viewer holds, so a hub that stops
//! answering does not blank the row; the popup says the hub did not answer.
//!
//! The same poll asks for the hub's plan-worth listing
//! (`GET /api/v1/account-limits/plan-worth`) when the viewer holds none or
//! holds one older than [`PLAN_WORTH_INTERVAL`]: the session's cost prices
//! each subscription request with its account's estimate from it
//! ([`AccountModel::plan_estimates`], `specs/Credentials-Management.md`
//! § Plan cost). The listing is not counted in [`AccountModel::asks`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_llm_cost::session_cost::PlanEstimates;
use ah_rest_api_contract::{
    AccountLimitWindow, AccountLimits, AccountLimitsList, AccountPickerItems, AccountRunway,
    AccountSwitchRefusalReason, AccountSwitchRequest, AccountSwitchResponse, PlanWorthList,
    format_span_ms, limit_eta_state,
};
use ah_rest_client::AccountSwitchClientError;
use futures::future::BoxFuture;

use crate::view_model::version_popup::{CHECKING, UNKNOWN, VersionRow};

/// How often the viewer asks the hub for the account limits while the popup
/// is closed.
pub const POLL_INTERVAL: Duration = Duration::from_secs(30);

/// How long the viewer keeps a plan-worth listing before it asks for a new
/// one: the hub keeps its own for five minutes, and `K` moves over hours.
pub const PLAN_WORTH_INTERVAL: Duration = Duration::from_secs(300);

/// The runway under which the segment is in the warning color
/// (§ Colors: "`color:warning` under 30 minutes").
pub const WARNING_RUNWAY_MS: i64 = 30 * 60 * 1000;

/// The most characters of a served name or plan the popup shows.
const MAX_SERVED_TEXT_CHARS: usize = 48;

/// Why a request for account data failed, in a fixed vocabulary: the viewer
/// never shows response text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountSourceError {
    /// Refused, unreachable, out of time or not an answer the viewer reads.
    NoAnswer,
    /// The hub answered with this status, not `2xx`.
    Http(u16),
}

impl AccountSourceError {
    /// The reason in words.
    pub fn reason(self) -> String {
        match self {
            Self::NoAnswer => "the hub did not answer".to_string(),
            Self::Http(status) => format!("the hub answered HTTP {status}"),
        }
    }
}

/// Where the viewer asks for the account data: the hub of a remote-proxy
/// launch ([`RestAccountSource`]).
pub trait AccountSource: Send + Sync {
    /// `GET /api/v1/account-limits`: every account with its windows and its
    /// runway.
    fn limits(&self) -> BoxFuture<'static, Result<AccountLimitsList, AccountSourceError>>;

    /// `GET /api/v1/account-picker?agent=<agent>&sessionId=<session>`: the
    /// accounts the session could be moved to, with their headroom.
    fn alternates(
        &self,
        agent: &str,
    ) -> BoxFuture<'static, Result<AccountPickerItems, AccountSourceError>>;

    /// `GET /api/v1/account-limits/plan-worth`: each priced plan series of
    /// the hub's accounts with its estimate of `K`.
    fn plan_worth(&self) -> BoxFuture<'static, Result<PlanWorthList, AccountSourceError>>;

    /// `POST /api/v1/sessions/{id}/account-switch`: the operator-initiated
    /// switch of the session's account (SVSB-AREQ7). Called only after the
    /// operator confirmed it.
    fn switch(
        &self,
        request: AccountSwitchRequest,
    ) -> BoxFuture<'static, Result<AccountSwitchResponse, AccountSwitchClientError>>;
}

/// [`AccountSource`] over the hub's REST API, as the launcher's client reads
/// it, for the session `session_id`.
pub struct RestAccountSource {
    client: ah_rest_client::RestClient,
    session_id: String,
}

impl RestAccountSource {
    /// A source reading `client`'s hub for `session_id`.
    pub fn new(client: ah_rest_client::RestClient, session_id: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client,
            session_id: session_id.into(),
        })
    }
}

/// A client error as the fixed vocabulary says it.
fn source_error(error: ah_rest_client::RestClientError) -> AccountSourceError {
    match error {
        ah_rest_client::RestClientError::ServerError { status, .. } => {
            AccountSourceError::Http(status.as_u16())
        }
        _ => AccountSourceError::NoAnswer,
    }
}

impl AccountSource for RestAccountSource {
    fn limits(&self) -> BoxFuture<'static, Result<AccountLimitsList, AccountSourceError>> {
        let client = self.client.clone();
        Box::pin(async move { client.get_account_limits().await.map_err(source_error) })
    }

    fn plan_worth(&self) -> BoxFuture<'static, Result<PlanWorthList, AccountSourceError>> {
        let client = self.client.clone();
        Box::pin(async move { client.get_plan_worth().await.map_err(source_error) })
    }

    fn alternates(
        &self,
        agent: &str,
    ) -> BoxFuture<'static, Result<AccountPickerItems, AccountSourceError>> {
        let (client, session_id, agent) = (
            self.client.clone(),
            self.session_id.clone(),
            agent.to_string(),
        );
        Box::pin(async move {
            client
                .get_account_picker(&agent, Some(&session_id), None)
                .await
                .map_err(source_error)
        })
    }

    fn switch(
        &self,
        request: AccountSwitchRequest,
    ) -> BoxFuture<'static, Result<AccountSwitchResponse, AccountSwitchClientError>> {
        let (client, session_id) = (self.client.clone(), self.session_id.clone());
        Box::pin(async move { client.post_account_switch(&session_id, &request).await })
    }
}

/// What the viewer holds of the operator's switch: nothing asked, the request
/// awaited, the answer, or the refusal in words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SwitchState {
    /// No switch was asked since the popup opened.
    #[default]
    Idle,
    /// The confirmed request is awaited (the proxy may take up to a minute).
    Sending,
    /// The hub switched the session: the account it was on and the one its
    /// next request uses.
    Switched {
        /// The account the session was on.
        previous: String,
        /// The account the session's next request uses.
        account: String,
    },
    /// The hub refused or did not answer; the session stays on its account.
    /// The reason, in words ([`switch_failure_words`]).
    Failed(String),
}

/// A refused or failed switch in words (§ Account popup, "The confirmation":
/// a refusal "is shown in words in the popup"). The viewer words each reason
/// itself, as for [`AccountSourceError`]: it never draws response text. At
/// most 45 characters, so `Not switched: <reason>` fits the popup's rows.
pub fn switch_failure_words(error: &AccountSwitchClientError) -> String {
    let words = match (error.status, error.reason, error.code.as_deref()) {
        (_, Some(AccountSwitchRefusalReason::Pinned), _) => {
            "the session was launched with a named account"
        }
        (_, Some(AccountSwitchRefusalReason::NoAlternate), _) => {
            "no other account is permitted and not limited"
        }
        (_, Some(AccountSwitchRefusalReason::TargetNotPermitted), _) => {
            "that account cannot be used now"
        }
        (Some(400), _, Some("unknown_strategy")) => "the proxy host does not serve that strategy",
        (Some(400), _, _) => "the hub refused the request",
        (Some(429), _, _) => "another switch is in progress, try again",
        (Some(503), _, _) => "no proxy is serving this session",
        (Some(504), _, _) => "the proxy did not answer in time",
        (Some(502), _, _) => "the proxy answered with an error",
        (Some(status), _, _) => return format!("the hub answered HTTP {status}"),
        (None, _, _) => "the hub did not answer",
    };
    words.to_string()
}

/// What the viewer holds of the alternates.
#[derive(Debug, Clone, Default)]
pub enum AlternatesState {
    /// Not asked: the popup was not opened.
    #[default]
    NotAsked,
    /// Asked, not answered.
    Loading,
    /// The picker's items for the session.
    Ready(Arc<AccountPickerItems>),
    /// The hub did not serve them.
    Failed(AccountSourceError),
}

/// What the viewer holds of the hub's answers, frozen for a frame.
#[derive(Debug, Clone, Default)]
pub struct AccountView {
    /// The last account limits the hub served; `None` before the first.
    pub list: Option<Arc<AccountLimitsList>>,
    /// Why the last request for them failed, when it did.
    pub list_error: Option<AccountSourceError>,
    /// Whether the first request is awaited.
    pub list_loading: bool,
    /// The alternates.
    pub alternates: AlternatesState,
    /// The operator's switch.
    pub switch: SwitchState,
}

#[derive(Debug, Default)]
struct Inner {
    /// The operator's switch ([`AccountModel::switch`]).
    switch: SwitchState,
    list: Option<Arc<AccountLimitsList>>,
    list_error: Option<AccountSourceError>,
    /// A request for the limits (a poll or an opening) is awaited.
    list_in_flight: bool,
    /// The opening's task (limits, then alternates) is running.
    opening_in_flight: bool,
    last_ask: Option<Instant>,
    alternates: AlternatesState,
    /// The minute (of the clock the viewer reads) the row was last drawn in.
    drawn_minute: Option<u64>,
    /// The plan-cost estimates of the last plan-worth listing the hub served,
    /// with the names of the accounts it lists as aliases of their ids.
    plan_estimates: Arc<PlanEstimates>,
    /// Bumped each time [`Self::plan_estimates`] changes.
    plan_generation: u64,
    /// When the plan-worth listing was last asked for.
    plan_asked: Option<Instant>,
}

/// The viewer's state of the hub's account data. See the module
/// documentation.
#[derive(Clone)]
pub struct AccountModel {
    inner: Arc<Mutex<Inner>>,
    source: Option<Arc<dyn AccountSource>>,
    changed: Arc<AtomicBool>,
    asks: Arc<AtomicUsize>,
    poll_interval: Duration,
}

impl std::fmt::Debug for AccountModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountModel")
            .field("source", &self.source.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for AccountModel {
    /// No source: nothing is asked and the segment and the popup are not
    /// offered.
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            source: None,
            changed: Arc::default(),
            asks: Arc::default(),
            poll_interval: POLL_INTERVAL,
        }
    }
}

impl AccountModel {
    /// Read the account data from `source`.
    pub fn set_source(&mut self, source: Arc<dyn AccountSource>) {
        self.source = Some(source);
    }

    /// Whether a source is attached: the account popup is offered.
    pub fn has_source(&self) -> bool {
        self.source.is_some()
    }

    /// Replace the interval between polls (a test's own clock).
    pub fn set_poll_interval(&mut self, interval: Duration) {
        self.poll_interval = interval;
    }

    /// Whether an answer arrived since the last call: a redraw is due.
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// How many requests the viewer made in all (limits and alternates).
    pub fn asks(&self) -> usize {
        self.asks.load(Ordering::Acquire)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The plan-cost estimates the session's cost prices subscription
    /// requests with: those of the hub's last plan-worth listing (none
    /// before one arrived, or without a source).
    pub fn plan_estimates(&self) -> Arc<PlanEstimates> {
        Arc::clone(&self.lock().plan_estimates)
    }

    /// A number that changes whenever [`Self::plan_estimates`] does, so the
    /// cost ledger knows to price again.
    pub fn plan_generation(&self) -> u64 {
        self.lock().plan_generation
    }

    /// What the viewer holds now.
    pub fn view(&self) -> AccountView {
        let inner = self.lock();
        AccountView {
            list: inner.list.clone(),
            list_error: inner.list_error,
            list_loading: inner.list_in_flight && inner.list.is_none(),
            alternates: inner.alternates.clone(),
            switch: inner.switch.clone(),
        }
    }

    /// The operator confirmed a switch (SVSB-AREQ7): send `request` to the hub
    /// on a task of this runtime, and keep the answer for the popup. Nothing
    /// is sent while another switch awaits its answer. After a switch the
    /// hub performed, the limits and the alternates of `agent` are asked
    /// again, so the runway and the popup follow it. A refusal leaves the
    /// session on its account, and the popup says why.
    pub fn switch(&self, request: AccountSwitchRequest, agent: Option<&str>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.lock().switch = SwitchState::Failed(AccountSourceError::NoAnswer.reason());
            return;
        };
        {
            let mut inner = self.lock();
            if inner.switch == SwitchState::Sending {
                return;
            }
            inner.switch = SwitchState::Sending;
        }
        let (inner, changed) = (Arc::clone(&self.inner), Arc::clone(&self.changed));
        let agent = agent.map(str::to_string);
        handle.spawn(async move {
            let result = source.switch(request).await;
            let state = match &result {
                Ok(answer) => SwitchState::Switched {
                    previous: answer.previous_account.clone(),
                    account: answer.account.clone(),
                },
                Err(error) => SwitchState::Failed(switch_failure_words(error)),
            };
            inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).switch = state;
            changed.store(true, Ordering::Release);
            if result.is_err() {
                return;
            }
            // The switch is done: read the limits and the alternates again,
            // as an opening of the popup does.
            let listed = source.limits().await;
            apply_limits(
                &mut inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                listed,
            );
            changed.store(true, Ordering::Release);
            if let Some(agent) = agent {
                let alternates = match source.alternates(&agent).await {
                    Ok(items) => AlternatesState::Ready(Arc::new(items)),
                    Err(error) => AlternatesState::Failed(error),
                };
                inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).alternates =
                    alternates;
                changed.store(true, Ordering::Release);
            }
        });
    }

    /// The session has a known account (`has_account`) and the clock reads
    /// `now_ms`: ask for the limits when none were asked for
    /// [`POLL_INTERVAL`], and say whether the row must be drawn again (an
    /// answer arrived, or the minute the countdown counts in has changed).
    pub fn tick(&self, has_account: bool, now_ms: u64) -> bool {
        let mut redraw = self.changed();
        if self.source.is_none() || !has_account {
            return redraw;
        }
        let due = {
            let inner = self.lock();
            !inner.list_in_flight
                && !inner.opening_in_flight
                && inner.last_ask.is_none_or(|at| at.elapsed() >= self.poll_interval)
        };
        if due {
            self.ask_limits();
        }
        let minute = now_ms / 60_000;
        let mut inner = self.lock();
        if inner.drawn_minute.replace(minute) != Some(minute) && inner.list.is_some() {
            redraw = true;
        }
        redraw
    }

    /// Ask the source for the limits, on a task of this runtime. Without a
    /// runtime to ask on the request fails as unanswered.
    fn ask_limits(&self) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let mut inner = self.lock();
            inner.list_error = Some(AccountSourceError::NoAnswer);
            inner.last_ask = Some(Instant::now());
            return;
        };
        let plan_due = {
            let mut inner = self.lock();
            inner.list_in_flight = true;
            inner.last_ask = Some(Instant::now());
            let due = inner.plan_asked.is_none_or(|at| at.elapsed() >= PLAN_WORTH_INTERVAL);
            if due {
                inner.plan_asked = Some(Instant::now());
            }
            due
        };
        self.asks.fetch_add(1, Ordering::AcqRel);
        let (inner, changed) = (Arc::clone(&self.inner), Arc::clone(&self.changed));
        let future = source.limits();
        let plan_future = plan_due.then(|| source.plan_worth());
        handle.spawn(async move {
            let result = future.await;
            {
                let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.list_in_flight = false;
                apply_limits(&mut guard, result);
            }
            changed.store(true, Ordering::Release);
            // A listing that fails keeps the estimates the viewer holds.
            if let Some(Ok(listed)) = match plan_future {
                Some(plan_future) => Some(plan_future.await),
                None => None,
            } {
                {
                    let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    apply_plan_worth(&mut guard, &listed);
                }
                changed.store(true, Ordering::Release);
            }
        });
    }

    /// The popup opened for the session's account `account` (its registry
    /// name, when the ledger has named one): ask the limits again and then the
    /// alternates of the account's agent, on one task. Asks nothing while an
    /// opening's answers are still awaited.
    pub fn open(&self, account: Option<&str>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let mut inner = self.lock();
            inner.list_error = Some(AccountSourceError::NoAnswer);
            inner.alternates = AlternatesState::Failed(AccountSourceError::NoAnswer);
            return;
        };
        {
            let mut inner = self.lock();
            if inner.opening_in_flight {
                return;
            }
            inner.opening_in_flight = true;
            inner.last_ask = Some(Instant::now());
            inner.alternates = AlternatesState::Loading;
            // The last switch's answer belongs to the popup that asked it.
            if inner.switch != SwitchState::Sending {
                inner.switch = SwitchState::Idle;
            }
        }
        self.asks.fetch_add(2, Ordering::AcqRel);
        let (inner, changed) = (Arc::clone(&self.inner), Arc::clone(&self.changed));
        let account = account.map(str::to_string);
        handle.spawn(async move {
            let listed = source.limits().await;
            let agent = {
                let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                apply_limits(&mut guard, listed);
                guard
                    .list
                    .as_deref()
                    .zip(account.as_deref())
                    .and_then(|(list, name)| find_account(list, name))
                    .map(|account| account.agent.clone())
            };
            changed.store(true, Ordering::Release);
            let alternates = match agent {
                Some(agent) => match source.alternates(&agent).await {
                    Ok(items) => AlternatesState::Ready(Arc::new(items)),
                    Err(error) => AlternatesState::Failed(error),
                },
                // Without the account's agent nothing can be asked: the
                // popup says the hub lists no such account.
                None => AlternatesState::NotAsked,
            };
            let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.alternates = alternates;
            guard.opening_in_flight = false;
            drop(guard);
            changed.store(true, Ordering::Release);
        });
    }
}

/// Keep a plan-worth listing's estimates (`ah_llm_usage::plan_estimates`,
/// the hub's own conversion, registry names included).
fn apply_plan_worth(inner: &mut Inner, listed: &PlanWorthList) {
    let estimates = ah_llm_usage::plan_estimates(listed);
    if *inner.plan_estimates != estimates {
        inner.plan_estimates = Arc::new(estimates);
        inner.plan_generation = inner.plan_generation.wrapping_add(1);
    }
}

/// Keep an answer; keep the last good answer when the request failed.
fn apply_limits(inner: &mut Inner, result: Result<AccountLimitsList, AccountSourceError>) {
    match result {
        Ok(list) => {
            inner.list = Some(Arc::new(list));
            inner.list_error = None;
        }
        Err(error) => inner.list_error = Some(error),
    }
}

/// The account `name` names in `list`: the account whose id (`<agent>:<name>`)
/// or registry name it is. A bare name two agents share is the first listed.
pub fn find_account<'a>(list: &'a AccountLimitsList, name: &str) -> Option<&'a AccountLimits> {
    list.accounts
        .iter()
        .find(|account| account.account_id == name)
        .or_else(|| list.accounts.iter().find(|account| account.name == name))
}

/// A served text with its control characters removed and cut to
/// [`MAX_SERVED_TEXT_CHARS`], so a hub cannot draw over the viewer.
fn clean(text: &str) -> String {
    let mut clean: String = text.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() > MAX_SERVED_TEXT_CHARS {
        clean = clean.chars().take(MAX_SERVED_TEXT_CHARS - 1).collect();
        clean.push('\u{2026}');
    }
    clean
}

/// A duration as the account limits page says it (`1h40m`, `2h`, `<1m`).
fn duration(ms: i64) -> String {
    ah_account_limits_hub::dense::short_duration(ms)
}

/// The account-wide windows of `account` the popup lists, in its order: the
/// 5-hour and weekly windows first, then the others a provider states.
fn account_wide_windows(account: &AccountLimits) -> Vec<&AccountLimitWindow> {
    const ORDER: [&str; 4] = ["rolling_5h", "weekly", "daily", "monthly"];
    ORDER
        .iter()
        .filter_map(|kind| {
            account
                .windows
                .iter()
                .find(|window| window.scope.is_empty() && window.window_kind == *kind)
        })
        .collect()
}

/// The runway the hub served for the account-wide window of `kind`.
fn served_runway<'a>(account: &'a AccountLimits, kind: &str) -> Option<&'a AccountRunway> {
    let runways = account.runway.as_ref()?;
    match kind {
        "rolling_5h" => runways.rolling_5h.as_ref(),
        "weekly" => runways.weekly.as_ref(),
        _ => None,
    }
}

/// How the segment is colored (§ Colors): the text color, the warning color
/// under 30 minutes, the error color while the account is limited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunwayTone {
    Normal,
    Warning,
    Error,
}

/// The runway segment's text, `⟳ 1h40m` or `⟳ resets 2h`
/// (§ Segments, "Runway").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunwaySegment {
    pub text: String,
    pub tone: RunwayTone,
}

/// The segment for `account` at `now_ms`, from what the hub served
/// (SVSB-AREQ7):
///
/// - `⟳ <duration>`: the time until the binding window reaches the rotation
///   point, the `exhausts_at` of the runway the hub names as `binding`;
/// - `⟳ resets <duration>`: no window exhausts before it resets (or the hub
///   serves no runway), so the account's nearest reset ahead of the
///   account-wide 5-hour and weekly windows;
/// - while a window is limited, `⟳ resets <duration>` in the error color,
///   until the last limited window resets.
///
/// `None` when the account has no such window with a reset ahead: the
/// segment is not shown.
pub fn runway_segment(account: &AccountLimits, now_ms: i64) -> Option<RunwaySegment> {
    let windows: Vec<&AccountLimitWindow> = account_wide_windows(account)
        .into_iter()
        .filter(|window| matches!(window.window_kind.as_str(), "rolling_5h" | "weekly"))
        .collect();
    if windows.is_empty() {
        return None;
    }
    // A limited window: the account is usable again when the last limited
    // one resets.
    let limited_until = windows
        .iter()
        .filter(|window| {
            window.status == "limited"
                || served_runway(account, &window.window_kind)
                    .is_some_and(|runway| runway.state == limit_eta_state::LIMITED)
        })
        .filter_map(|window| {
            served_runway(account, &window.window_kind)
                .filter(|runway| runway.state == limit_eta_state::LIMITED)
                .and_then(|runway| runway.at_ms)
                .or(window.reset_at_ms)
        })
        .filter(|at| *at > now_ms)
        .max();
    if let Some(until) = limited_until {
        return Some(RunwaySegment {
            text: format!("\u{27f3} resets {}", duration(until - now_ms)),
            tone: RunwayTone::Error,
        });
    }
    let binding = account
        .runway
        .as_ref()
        .and_then(|runways| runways.binding.as_deref())
        .and_then(|kind| served_runway(account, kind))
        .filter(|runway| runway.state == limit_eta_state::EXHAUSTS_AT)
        .and_then(|runway| runway.at_ms)
        .filter(|at| *at > now_ms);
    if let Some(at) = binding {
        let left = at - now_ms;
        return Some(RunwaySegment {
            text: format!("\u{27f3} {}", duration(left)),
            tone: if left < WARNING_RUNWAY_MS {
                RunwayTone::Warning
            } else {
                RunwayTone::Normal
            },
        });
    }
    let reset = windows
        .iter()
        .filter_map(|window| window.reset_at_ms)
        .filter(|at| *at > now_ms)
        .min()?;
    Some(RunwaySegment {
        text: format!("\u{27f3} resets {}", duration(reset - now_ms)),
        tone: RunwayTone::Normal,
    })
}

fn figure(label: &str, value: impl Into<String>) -> VersionRow {
    VersionRow::Figure {
        label: label.to_string(),
        value: value.into(),
    }
}

fn heading(text: impl Into<String>) -> VersionRow {
    VersionRow::Heading(text.into())
}

fn note(text: impl Into<String>) -> VersionRow {
    VersionRow::Note(text.into())
}

/// A window's name in the popup.
fn window_title(kind: &str) -> &'static str {
    match kind {
        "rolling_5h" => "5-hour window",
        "weekly" => "Weekly window",
        "daily" => "Daily window",
        "monthly" => "Monthly window",
        _ => "Window",
    }
}

/// A runway as a figure's value: the time left, or the word for its state.
fn runway_value(runway: &AccountRunway, now_ms: i64) -> String {
    match (runway.state.as_str(), runway.at_ms) {
        (limit_eta_state::EXHAUSTS_AT, Some(at)) if at > now_ms => duration(at - now_ms),
        (limit_eta_state::NOT_BEFORE_RESET, _) => "not before the reset".to_string(),
        (limit_eta_state::LIMITED, _) => "limited".to_string(),
        (limit_eta_state::IDLE, _) => "idle".to_string(),
        _ => UNKNOWN.to_string(),
    }
}

/// The rows of the window `window` of `account`: its utilization, its reset
/// and, for the windows the hub serves a runway for, the fleet's burn rate
/// and the runway.
fn window_rows(
    account: &AccountLimits,
    window: &AccountLimitWindow,
    now_ms: i64,
) -> Vec<VersionRow> {
    let mut rows = vec![heading(window_title(&window.window_kind))];
    rows.push(figure(
        "Used",
        window
            .used_percent
            .map_or_else(|| UNKNOWN.to_string(), |used| format!("{used:.0}%")),
    ));
    rows.push(figure(
        "Resets in",
        match window.reset_at_ms {
            Some(at) if at > now_ms => duration(at - now_ms),
            _ => UNKNOWN.to_string(),
        },
    ));
    if let Some(runway) = served_runway(account, &window.window_kind) {
        rows.push(figure(
            "Burn rate",
            runway
                .rate_pct_per_hour
                .map_or_else(|| UNKNOWN.to_string(), |rate| format!("{rate:.1}%/h")),
        ));
        rows.push(figure("Runway", runway_value(runway, now_ms)));
    }
    rows
}

/// The alternates group: the accounts the hub offers to move the session to,
/// in the order it serves them, with their headroom.
fn alternates_rows(current: &str, state: &AlternatesState, now_ms: i64) -> Vec<VersionRow> {
    let mut rows = vec![heading("Alternates")];
    match state {
        AlternatesState::NotAsked | AlternatesState::Loading => {
            rows.push(figure("Alternates", CHECKING));
        }
        AlternatesState::Failed(error) => rows.push(note(error.reason())),
        AlternatesState::Ready(items) if items.pinned => {
            rows.push(note(
                "launched with a named account: the proxy picks no alternate",
            ));
        }
        AlternatesState::Ready(items) => {
            let choosable: Vec<_> = items
                .accounts
                .iter()
                .filter(|account| {
                    !account.current && account.disabled.is_none() && account.account != current
                })
                .collect();
            if choosable.is_empty() {
                rows.push(note("no other account is available"));
            }
            for account in choosable {
                let label = match &account.plan {
                    Some(plan) => format!("{} \u{b7} {}", clean(&account.account), clean(plan)),
                    None => clean(&account.account),
                };
                let value = match &account.headroom {
                    Some(headroom) => {
                        let left = (headroom.remaining_fraction.clamp(0.0, 1.0) * 100.0).round();
                        let mut text = format!("{left:.0}% left ({})", clean(&headroom.window));
                        if let Some(reset) = account.resets_at_ms.filter(|at| *at > now_ms) {
                            text.push_str(&format!(
                                " \u{b7} resets in {}",
                                format_span_ms(reset - now_ms)
                            ));
                        }
                        text
                    }
                    None => "no reading".to_string(),
                };
                rows.push(figure(&label, value));
            }
        }
    }
    rows
}

/// The Switch Account button's label.
pub const SWITCH_BUTTON_LABEL: &str = "[ Switch Account ]";

/// Why the button is disabled for a session launched with a named account
/// (§ Account popup: "shows the button disabled with that reason").
pub const PINNED_REASON: &str = "pinned";

/// The Switch Account button (§ Account popup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchButton {
    /// It opens the account picker.
    Enabled,
    /// It does nothing; the reason is drawn beside it.
    Disabled(&'static str),
}

/// The agent of the session's account `account`, as the hub's account limits
/// name it: the agent whose accounts the picker lists.
pub fn session_agent(account: Option<&str>, view: &AccountView) -> Option<String> {
    let list = view.list.as_deref()?;
    find_account(list, &clean(account?)).map(|found| found.agent.clone())
}

/// The button for the session's account `account`: offered once the hub has
/// listed the account (the picker needs its agent), disabled with
/// [`PINNED_REASON`] for a session launched with a named account (`pinned`
/// of the picker's answer).
pub fn switch_button(account: Option<&str>, view: &AccountView) -> Option<SwitchButton> {
    session_agent(account, view)?;
    match &view.alternates {
        AlternatesState::Ready(items) if items.pinned => {
            Some(SwitchButton::Disabled(PINNED_REASON))
        }
        _ => Some(SwitchButton::Enabled),
    }
}

/// The notes under the button that say what became of the operator's switch:
/// awaited, done, or refused in words with the session staying on its
/// account.
pub fn switch_note_rows(state: &SwitchState) -> Vec<VersionRow> {
    match state {
        SwitchState::Idle => Vec::new(),
        SwitchState::Sending => vec![note("switching\u{2026}")],
        SwitchState::Switched { account, .. } => vec![note(format!(
            "Switched to {}: the next request uses it",
            clean(account)
        ))],
        SwitchState::Failed(words) => vec![
            note(format!("Not switched: {words}")),
            note("The session stays on its account"),
        ],
    }
}

/// The account popup's rows (§ Account popup), in order: the active account
/// and its plan, each window with its utilization, reset, burn rate and
/// runway, then the alternates. `account` is the session's account as the
/// usage ledger names it, `now_ms` the viewer's clock.
pub fn account_popup_rows(
    account: Option<&str>,
    view: &AccountView,
    now_ms: i64,
) -> Vec<VersionRow> {
    let Some(name) = account else {
        return vec![note("no request of this session has named its account yet")];
    };
    let name = clean(name);
    let Some(list) = view.list.as_deref() else {
        let mut rows = vec![heading(name)];
        match view.list_error {
            Some(error) => rows.push(note(error.reason())),
            None => rows.push(figure("Account", CHECKING)),
        }
        return rows;
    };
    let Some(active) = find_account(list, &name) else {
        return vec![heading(name), note("the hub lists no such account")];
    };
    let mut rows = vec![heading(clean(&active.name))];
    // The plan as the picker words it for the account (`Claude Max 20x`) once
    // it answered, else the provider's tier as the limits state it.
    let worded_plan = match &view.alternates {
        AlternatesState::Ready(items) => items
            .accounts
            .iter()
            .find(|candidate| candidate.account == active.name)
            .and_then(|candidate| candidate.plan.as_deref()),
        _ => None,
    };
    rows.push(figure(
        "Plan",
        worded_plan
            .or(active.plan_tier.as_deref())
            .map_or_else(|| UNKNOWN.to_string(), clean),
    ));
    if let Some(error) = view.list_error {
        rows.push(note(format!("{}; showing the last answer", error.reason())));
    }
    for window in account_wide_windows(active) {
        rows.extend(window_rows(active, window, now_ms));
    }
    rows.extend(alternates_rows(&name, &view.alternates, now_ms));
    rows
}

#[cfg(test)]
mod tests {
    //! The segment's rules over served values: pure functions, no mock.

    use ah_rest_api_contract::AccountRunways;

    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const MIN: i64 = 60_000;

    fn window(kind: &str, used: f64, reset_in_ms: Option<i64>) -> AccountLimitWindow {
        AccountLimitWindow {
            window_kind: kind.to_string(),
            scope: String::new(),
            label: None,
            used_percent: Some(used),
            used: None,
            limit_value: None,
            unit: None,
            status: "ok".to_string(),
            reset_at_ms: reset_in_ms.map(|ms| NOW + ms),
            window_seconds: None,
            observed_at_ms: NOW,
            freshness: "fresh".to_string(),
            source: "proxy_header".to_string(),
            source_detail: None,
            device_id: "dev".to_string(),
        }
    }

    fn account(windows: Vec<AccountLimitWindow>, runway: Option<AccountRunways>) -> AccountLimits {
        serde_json::from_value(serde_json::json!({
            "account_id": "claude:work",
            "agent": "claude",
            "name": "work",
            "limit_provider": "anthropic",
            "plan_tier": "max_20x",
            "signed_in": "signed_in",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "windows": windows,
            "credentials": [],
            "collectors": [],
            "no_limit_source": false,
            "runway": runway,
        }))
        .expect("an account")
    }

    fn runway(state: &str, at_ms: Option<i64>, rate: Option<f64>) -> AccountRunway {
        AccountRunway {
            state: state.to_string(),
            at_ms,
            rate_pct_per_hour: rate,
        }
    }

    #[test]
    fn the_binding_window_gives_the_countdown() {
        let account = account(
            vec![window("rolling_5h", 40.0, Some(180 * MIN))],
            Some(AccountRunways {
                rolling_5h: Some(runway("exhausts_at", Some(NOW + 100 * MIN), Some(36.0))),
                weekly: None,
                binding: Some("rolling_5h".to_string()),
            }),
        );
        assert_eq!(
            runway_segment(&account, NOW),
            Some(RunwaySegment {
                text: "\u{27f3} 1h40m".to_string(),
                tone: RunwayTone::Normal
            })
        );
        // Under 30 minutes the segment is in the warning color.
        let segment = runway_segment(&account, NOW + 80 * MIN).expect("segment");
        assert_eq!(segment.text, "\u{27f3} 20m");
        assert_eq!(segment.tone, RunwayTone::Warning);
        // The boundary is the spec's 30 minutes: 45m and exactly 30m left are
        // in the text color, 29m is in the warning color.
        for (elapsed, left, tone) in [
            (55, "45m", RunwayTone::Normal),
            (70, "30m", RunwayTone::Normal),
            (71, "29m", RunwayTone::Warning),
        ] {
            let segment = runway_segment(&account, NOW + elapsed * MIN).expect("segment");
            assert_eq!(segment.text, format!("\u{27f3} {left}"));
            assert_eq!(segment.tone, tone, "{left} left");
        }
    }

    #[test]
    fn no_binding_window_gives_the_nearest_reset() {
        let account = account(
            vec![
                window("rolling_5h", 10.0, Some(120 * MIN)),
                window("weekly", 20.0, Some(3 * 24 * 60 * MIN)),
            ],
            Some(AccountRunways {
                rolling_5h: Some(runway("not_before_reset", None, Some(2.0))),
                weekly: Some(runway("idle", None, Some(0.0))),
                binding: None,
            }),
        );
        assert_eq!(
            runway_segment(&account, NOW).expect("segment").text,
            "\u{27f3} resets 2h"
        );
        // A hub that serves no runway still has its reset.
        let bare = self::account(vec![window("rolling_5h", 10.0, Some(45 * MIN))], None);
        assert_eq!(
            runway_segment(&bare, NOW).expect("segment").text,
            "\u{27f3} resets 45m"
        );
    }

    #[test]
    fn a_limited_window_is_in_the_error_color_until_it_resets() {
        let mut limited = window("rolling_5h", 100.0, Some(70 * MIN));
        limited.status = "limited".to_string();
        let account = account(
            vec![limited],
            Some(AccountRunways {
                rolling_5h: Some(runway("limited", Some(NOW + 70 * MIN), Some(0.0))),
                weekly: None,
                binding: None,
            }),
        );
        let segment = runway_segment(&account, NOW).expect("segment");
        assert_eq!(segment.text, "\u{27f3} resets 1h10m");
        assert_eq!(segment.tone, RunwayTone::Error);
    }

    #[test]
    fn an_account_without_windows_or_resets_has_no_segment() {
        assert_eq!(runway_segment(&account(vec![], None), NOW), None);
        assert_eq!(
            runway_segment(&account(vec![window("rolling_5h", 10.0, None)], None), NOW),
            None
        );
        // A window that reset is not ahead.
        assert_eq!(
            runway_segment(
                &account(vec![window("rolling_5h", 10.0, Some(-MIN))], None),
                NOW
            ),
            None
        );
    }

    #[test]
    fn served_text_is_cleaned() {
        assert_eq!(clean("wo\u{1b}[31mrk\n"), "wo[31mrk");
        assert_eq!(
            clean(&"x".repeat(100)).chars().count(),
            MAX_SERVED_TEXT_CHARS
        );
    }
}
