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
//! [`AccountModel::tick`] polls the source for the account limits while a
//! source is attached and the session has a known account, so the segment is
//! on the row without the popup being open. A host runs a viewer per session,
//! so the poll is paced ([`ah_rest_client::herd::PollPacer`]; RA-M11): the
//! first poll is drawn within the first [`POLL_INTERVAL`], each later wait is
//! the interval ±20 %, drawn again every time, and while the hub fails (a
//! `5xx` or `429`, no answer) the waits grow to 2 minutes and honour its
//! `Retry-After`. [`AccountModel::open`] (the popup opened) asks again at once
//! and then asks for the alternates of the account's agent, on one task; the
//! operator's asks are not paced. A request that fails keeps the last answer
//! the viewer holds, so a hub that stops answering does not blank the row;
//! the popup says the hub did not answer.
//!
//! A source that is fed by a stream ([`AccountSource::live`]; RA-M3, the
//! daemon's relay of the hub's account limits) is not polled while it says
//! so ([`SourceState::Pushed`]): each list it is pushed is the model's
//! answer, at once. When it says [`SourceState::Poll`] (no relay serves this
//! launch's hub) the model polls it as above, every
//! [`AccountSource::poll_interval`] when the source names one.
//!
//! A viewer's loop waits on the model, not on a clock: [`AccountModel::answers`]
//! wakes it when an answer arrived or a pushed list changed, and
//! [`AccountModel::next_look`] says when a timed look is due (the next poll,
//! or the minute the countdown next turns over), `None` when nothing is.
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
use ah_rest_client::herd::{HubFailure, PollPacer};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use rand::SeedableRng as _;
use rand::rngs::StdRng;

use crate::view_model::version_popup::{CHECKING, UNKNOWN, VersionRow};

/// How often the viewer asks the hub for the account limits while the popup
/// is closed, on average: each wait is drawn within ±20 % of it.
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
    /// What the failure says about the hub, for the poll's pacing: no
    /// answer, a `5xx` or a `429` is the hub failing.
    pub fn failure(self) -> HubFailure {
        match self {
            Self::NoAnswer => HubFailure::Failing,
            Self::Http(status) => HubFailure::of_status(status),
        }
    }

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

    /// [`Self::limits`], with the hub's `Retry-After` of a refusal, which the
    /// poll honours. A source that cannot read it reports none.
    fn limits_with_retry_after(
        &self,
    ) -> BoxFuture<'static, Result<AccountLimitsList, (AccountSourceError, Option<Duration>)>> {
        let limits = self.limits();
        Box::pin(async move { limits.await.map_err(|error| (error, None)) })
    }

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

    /// Whether the source is fed by a stream: its state now, then each
    /// change ([`SourceState`]). `None` (the default): a polled source.
    fn live(&self) -> Option<BoxStream<'static, SourceState>> {
        None
    }

    /// The interval between polls this source wants, when it is polled;
    /// `None` (the default): [`POLL_INTERVAL`].
    fn poll_interval(&self) -> Option<Duration> {
        None
    }

    /// The span the FIRST poll is drawn over, for a source whose interval is
    /// too long to wait out before the view shows anything (the daemon
    /// source's 5-minute hub fallback); `None` (the default): the whole
    /// interval. Only the first read moves earlier: the cadence after it is
    /// the interval's, so a launch adds no read.
    fn first_poll_spread(&self) -> Option<Duration> {
        None
    }
}

/// The pacer of a model's poll: `interval`, its first poll drawn over
/// `first_spread` when the source names one.
fn new_pacer(interval: Duration, first_spread: Option<Duration>) -> PollPacer {
    let pacer = PollPacer::new(interval);
    match first_spread {
        Some(spread) => pacer.with_first_spread(spread),
        None => pacer,
    }
}

/// What a stream-fed source ([`AccountSource::live`]) says of itself.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceState {
    /// The stream feeds the source: do not poll. The list, when it has one
    /// (`None` while it connects, or reconnects with nothing yet).
    Pushed(Option<Arc<AccountLimitsList>>),
    /// No stream feeds the source now: poll it.
    Poll,
}

/// "Something the viewer shows changed": set by every answer and every
/// pushed change, taken by the redraw ([`AccountModel::changed`]), awaited by
/// a viewer's loop ([`Self::arrived`]).
#[derive(Debug, Default)]
pub struct Changed {
    flag: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Changed {
    fn set(&self) {
        self.flag.store(true, Ordering::Release);
        // One stored permit: a set before the loop awaits is not lost.
        self.notify.notify_one();
    }

    fn take(&self) -> bool {
        self.flag.swap(false, Ordering::AcqRel)
    }

    /// Resolves once something changed since the last [`AccountModel::changed`]
    /// (at once when it already has). It can resolve once more after a
    /// change the redraw already took, which costs one look.
    pub async fn arrived(&self) {
        if self.flag.load(Ordering::Acquire) {
            return;
        }
        self.notify.notified().await;
    }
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
        let limits = self.limits_with_retry_after();
        Box::pin(async move { limits.await.map_err(|(error, _)| error) })
    }

    fn limits_with_retry_after(
        &self,
    ) -> BoxFuture<'static, Result<AccountLimitsList, (AccountSourceError, Option<Duration>)>> {
        let client = self.client.clone();
        Box::pin(async move {
            client
                .get_account_limits_with_retry_after()
                .await
                .map_err(|failure| (source_error(failure.error), failure.retry_after))
        })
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

#[derive(Debug)]
struct Inner {
    /// The operator's switch ([`AccountModel::switch`]).
    switch: SwitchState,
    list: Option<Arc<AccountLimitsList>>,
    list_error: Option<AccountSourceError>,
    /// A request for the limits (a poll or an opening) is awaited.
    list_in_flight: bool,
    /// The opening's task (limits, then alternates) is running.
    opening_in_flight: bool,
    alternates: AlternatesState,
    /// The minute (of the clock the viewer reads) the row was last drawn in.
    drawn_minute: Option<u64>,
    /// The poll's pacing; made at the first tick, for the interval then set.
    pacer: Option<PollPacer>,
    /// When the next poll is due; `None` while one is awaited.
    next_poll: Option<Instant>,
    /// The wait an answer chose, counted from the next tick's clock.
    answered_wait: Option<Duration>,
    /// The source of the poll's draws.
    rng: StdRng,
    /// A stream feeds the source ([`SourceState::Pushed`]): no poll.
    pushed: bool,
    /// The task following the source's stream was started.
    following: bool,
    /// The plan-cost estimates of the last plan-worth listing the hub served,
    /// with the names of the accounts it lists as aliases of their ids.
    plan_estimates: Arc<PlanEstimates>,
    /// Bumped each time [`Self::plan_estimates`] changes.
    plan_generation: u64,
    /// When the plan-worth listing was last asked for.
    plan_asked: Option<Instant>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            switch: SwitchState::default(),
            list: None,
            list_error: None,
            list_in_flight: false,
            opening_in_flight: false,
            alternates: AlternatesState::default(),
            drawn_minute: None,
            pacer: None,
            next_poll: None,
            answered_wait: None,
            rng: StdRng::from_entropy(),
            pushed: false,
            following: false,
            plan_estimates: Arc::default(),
            plan_generation: 0,
            plan_asked: None,
        }
    }
}

impl Inner {
    /// The limits request ended with `result`: the wait before the next
    /// poll, as the pacer draws it. A failure that starts a backoff is
    /// logged at info, and each later one at debug, so a restart's spread
    /// shows in the wrapper's log without flooding it.
    fn pace(
        &mut self,
        interval: Duration,
        result: &Result<(), (AccountSourceError, Option<Duration>)>,
    ) -> Duration {
        let pacer = self.pacer.get_or_insert_with(|| PollPacer::new(interval));
        match *result {
            Ok(()) => pacer.answered(&mut self.rng),
            Err((error, retry_after)) => {
                let was_backing_off = pacer.backing_off();
                let wait = pacer.failed(error.failure(), retry_after, &mut self.rng);
                if pacer.backing_off() && !was_backing_off {
                    tracing::info!(
                        reason = %error.reason(),
                        ?retry_after,
                        next_poll_in = ?wait,
                        "the hub failed the account-limits poll; backing off"
                    );
                } else {
                    tracing::debug!(
                        reason = %error.reason(),
                        ?retry_after,
                        next_poll_in = ?wait,
                        "the account-limits poll failed"
                    );
                }
                wait
            }
        }
    }
}

/// The viewer's state of the hub's account data. See the module
/// documentation.
#[derive(Clone)]
pub struct AccountModel {
    inner: Arc<Mutex<Inner>>,
    source: Option<Arc<dyn AccountSource>>,
    changed: Arc<Changed>,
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

    /// Draw the poll's waits from a source seeded with `seed`, so a test
    /// draws the same waits every run.
    pub fn set_random_seed(&mut self, seed: u64) {
        self.lock().rng = StdRng::seed_from_u64(seed);
    }

    /// How long after `now` the next poll is due: `None` before the first
    /// tick and while a poll is awaited, or its answer is not yet scheduled.
    pub fn next_poll_in(&self, now: Instant) -> Option<Duration> {
        let inner = self.lock();
        inner.next_poll.map(|at| at.saturating_duration_since(now))
    }

    /// Whether an answer arrived since the last call: a redraw is due.
    pub fn changed(&self) -> bool {
        self.changed.take()
    }

    /// The change signal a viewer's loop awaits ([`Changed::arrived`]): set
    /// by every answer, poll or opening, and every change of a stream-fed
    /// source.
    pub fn answers(&self) -> Arc<Changed> {
        Arc::clone(&self.changed)
    }

    /// How long after now the viewer must look again without being woken
    /// ([`Self::answers`]); see [`Self::next_look_at`].
    pub fn next_look(&self, has_account: bool, now_ms: i64) -> Option<Duration> {
        self.next_look_at(has_account, now_ms, Instant::now())
    }

    /// [`Self::next_look`] with the poll's clock reading `now`: the earlier
    /// of the next poll and, while the countdown is shown, the minute it next
    /// turns over (`now_ms` on the clock it counts with). `None` when nothing
    /// is timed: no source, no account, or a stream-fed source and no list.
    /// Zero when a tick is due to schedule the poll (none ticked yet, or an
    /// answer's wait is not scheduled).
    pub fn next_look_at(&self, has_account: bool, now_ms: i64, now: Instant) -> Option<Duration> {
        if self.source.is_none() || !has_account {
            return None;
        }
        let inner = self.lock();
        let poll = if inner.pushed || inner.list_in_flight || inner.opening_in_flight {
            None
        } else if inner.pacer.is_none() || inner.answered_wait.is_some() {
            Some(Duration::ZERO)
        } else {
            inner.next_poll.map(|at| at.saturating_duration_since(now))
        };
        let minute = inner.list.is_some().then(|| {
            let into = u64::try_from(now_ms.rem_euclid(60_000)).unwrap_or(0);
            Duration::from_millis(60_000 - into)
        });
        match (poll, minute) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The interval the poll paces around: the source's, else the model's.
    fn interval(&self) -> Duration {
        self.source
            .as_ref()
            .and_then(|source| source.poll_interval())
            .unwrap_or(self.poll_interval)
    }

    /// The span the first poll is drawn over, when the source names one
    /// ([`AccountSource::first_poll_spread`]).
    fn first_spread(&self) -> Option<Duration> {
        self.source.as_ref().and_then(|source| source.first_poll_spread())
    }

    /// Follow a stream-fed source's state on a task of this runtime, once.
    /// The task holds the model's state weakly: it ends with the model, or
    /// with the source's stream.
    fn follow_source(&self, handle: &tokio::runtime::Handle) {
        let Some(source) = self.source.as_ref() else {
            return;
        };
        {
            let mut inner = self.lock();
            if inner.following {
                return;
            }
            inner.following = true;
        }
        let Some(mut states) = source.live() else {
            return;
        };
        let (inner, changed) = (Arc::downgrade(&self.inner), Arc::clone(&self.changed));
        let (interval, first_spread) = (self.interval(), self.first_spread());
        handle.spawn(async move {
            while let Some(state) = states.next().await {
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                apply_source_state(&mut guard, interval, first_spread, state);
                drop(guard);
                changed.set();
            }
        });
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
            changed.set();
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
            changed.set();
            if let Some(agent) = agent {
                let alternates = match source.alternates(&agent).await {
                    Ok(items) => AlternatesState::Ready(Arc::new(items)),
                    Err(error) => AlternatesState::Failed(error),
                };
                inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).alternates =
                    alternates;
                changed.set();
            }
        });
    }

    /// The session has a known account (`has_account`) and the clock reads
    /// `now_ms`: ask for the limits when the paced poll is due (see the
    /// module documentation), and say whether the row must be drawn again
    /// (an answer arrived, or the minute the countdown counts in has
    /// changed).
    pub fn tick(&self, has_account: bool, now_ms: u64) -> bool {
        self.tick_at(has_account, now_ms, Instant::now())
    }

    /// [`Self::tick`] with the poll's clock reading `now`. The first tick
    /// schedules the first poll within the interval; a tick after an answer
    /// schedules the next one from `now`.
    pub fn tick_at(&self, has_account: bool, now_ms: u64, now: Instant) -> bool {
        let mut redraw = self.changed();
        if self.source.is_none() || !has_account {
            return redraw;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.follow_source(&handle);
        }
        let interval = self.interval();
        let first_spread = self.first_spread();
        let due = {
            let mut inner = self.lock();
            let inner = &mut *inner;
            if inner.pacer.is_none() {
                let pacer = new_pacer(interval, first_spread);
                inner.next_poll = Some(now + pacer.first_wait(&mut inner.rng));
                inner.pacer = Some(pacer);
            }
            if let Some(wait) = inner.answered_wait.take() {
                inner.next_poll = Some(now + wait);
            }
            !inner.pushed
                && !inner.list_in_flight
                && !inner.opening_in_flight
                && inner.next_poll.is_some_and(|at| now >= at)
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
        let interval = self.interval();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let mut inner = self.lock();
            inner.list_error = Some(AccountSourceError::NoAnswer);
            inner.next_poll = None;
            let wait = inner.pace(interval, &Err((AccountSourceError::NoAnswer, None)));
            inner.answered_wait = Some(wait);
            return;
        };
        let plan_due = {
            let mut inner = self.lock();
            inner.list_in_flight = true;
            inner.next_poll = None;
            let due = inner.plan_asked.is_none_or(|at| at.elapsed() >= PLAN_WORTH_INTERVAL);
            if due {
                inner.plan_asked = Some(Instant::now());
            }
            due
        };
        self.asks.fetch_add(1, Ordering::AcqRel);
        let (inner, changed) = (Arc::clone(&self.inner), Arc::clone(&self.changed));
        let future = source.limits_with_retry_after();
        let plan_future = plan_due.then(|| source.plan_worth());
        handle.spawn(async move {
            let result = future.await;
            // The guard is released in its own block, not by `drop`: a guard
            // dropped by name still counts as held across the plan-worth
            // await below, and the task would not be `Send`.
            {
                let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.list_in_flight = false;
                // A stream began feeding the source while the poll was out: its
                // list stands, and no poll is scheduled.
                if !guard.pushed {
                    apply_paced_limits(&mut guard, interval, result);
                }
            }
            changed.set();
            // A listing that fails keeps the estimates the viewer holds.
            if let Some(Ok(listed)) = match plan_future {
                Some(plan_future) => Some(plan_future.await),
                None => None,
            } {
                {
                    let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    apply_plan_worth(&mut guard, &listed);
                }
                changed.set();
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
            inner.alternates = AlternatesState::Loading;
            // The last switch's answer belongs to the popup that asked it.
            if inner.switch != SwitchState::Sending {
                inner.switch = SwitchState::Idle;
            }
        }
        self.asks.fetch_add(2, Ordering::AcqRel);
        let (inner, changed) = (Arc::clone(&self.inner), Arc::clone(&self.changed));
        let account = account.map(str::to_string);
        let interval = self.interval();
        handle.spawn(async move {
            let listed = source.limits_with_retry_after().await;
            let agent = {
                let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                // The opening's answer counts as a poll: the next one is a
                // paced wait after it. A stream-fed source is not polled.
                if guard.pushed {
                    apply_limits(&mut guard, listed.map_err(|(error, _)| error));
                } else {
                    apply_paced_limits(&mut guard, interval, listed);
                }
                guard
                    .list
                    .as_deref()
                    .zip(account.as_deref())
                    .and_then(|(list, name)| find_account(list, name))
                    .map(|account| account.agent.clone())
            };
            changed.set();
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
            changed.set();
        });
    }
}

/// [`apply_limits`] for a request the poll's pacing counts: also the wait
/// before the next poll, which the next tick schedules.
fn apply_paced_limits(
    inner: &mut Inner,
    interval: Duration,
    result: Result<AccountLimitsList, (AccountSourceError, Option<Duration>)>,
) {
    let outcome = result.as_ref().map(|_| ()).map_err(|failure| *failure);
    let wait = inner.pace(interval, &outcome);
    inner.answered_wait = Some(wait);
    apply_limits(inner, result.map_err(|(error, _)| error));
}

/// A stream-fed source's `state` ([`SourceState`]): a pushed list is the
/// answer and no poll is due; a source that falls back to polling is polled
/// from a draw within one `interval`, so the viewers of a host that lost its
/// relay together do not poll together.
fn apply_source_state(
    inner: &mut Inner,
    interval: Duration,
    first_spread: Option<Duration>,
    state: SourceState,
) {
    match state {
        SourceState::Pushed(list) => {
            inner.pushed = true;
            inner.next_poll = None;
            inner.answered_wait = None;
            if let Some(list) = list {
                inner.list = Some(list);
                inner.list_error = None;
            }
        }
        SourceState::Poll => {
            if inner.pushed {
                inner.pushed = false;
                let pacer = inner.pacer.get_or_insert_with(|| new_pacer(interval, first_spread));
                inner.answered_wait = Some(pacer.first_wait(&mut inner.rng));
            }
        }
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
/// The cost popup's two account rows (`specs/Session-Viewer-Status-Bar.md`
/// § Cost popup, SVSB-AREQ17): the account in use, its limits and their
/// resets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostPopupAccount {
    /// The `Account` row's value: the account that served the session's
    /// latest request, then its plan when the hub lists one
    /// (`work-api · max_20x`).
    pub account: String,
    /// The `Limits` row; `None` with no hub to read the limits from, or when
    /// the account has neither a 5-hour nor a weekly window.
    pub limits: Option<CostPopupLimits>,
}

/// The cost popup's `Limits` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostPopupLimits {
    /// `5h 42%, resets 1h40m · week 18%, resets 3d4h`, a limited window read
    /// `5h limited, resets 1h10m`; `checking…` before the hub's first answer,
    /// `unknown` with no answer at all.
    pub text: String,
    /// A window is limited: the value is drawn in the error color.
    pub limited: bool,
}

/// A window's short name in the cost popup's `Limits` row.
fn short_window_name(kind: &str) -> &'static str {
    match kind {
        "rolling_5h" => "5h",
        _ => "week",
    }
}

/// The cost popup's account rows for the session's `account` (the one its
/// latest request names), from what the hub served (`view`), when a hub
/// serves the session's account (`has_source`), at `now_ms`. `None` before a
/// request names an account. Without a hub the `Account` row stands alone;
/// the limits are the account-wide 5-hour and weekly windows, the daily and
/// monthly ones being left to the account popup. A later failure keeps the
/// last answer, as the runway does.
pub fn cost_popup_account(
    account: Option<&str>,
    view: &AccountView,
    has_source: bool,
    now_ms: i64,
) -> Option<CostPopupAccount> {
    let name = clean(account?);
    if !has_source {
        return Some(CostPopupAccount {
            account: name,
            limits: None,
        });
    }
    let waiting = |text: &str| CostPopupLimits {
        text: text.to_string(),
        limited: false,
    };
    let Some(list) = view.list.as_deref() else {
        let text = if view.list_error.is_some() {
            UNKNOWN
        } else {
            CHECKING
        };
        return Some(CostPopupAccount {
            account: name,
            limits: Some(waiting(text)),
        });
    };
    let Some(active) = find_account(list, &name) else {
        return Some(CostPopupAccount {
            account: name,
            limits: Some(waiting(UNKNOWN)),
        });
    };
    let account = match active.plan_tier.as_deref() {
        Some(plan) if !plan.is_empty() => format!("{} \u{b7} {}", clean(&active.name), clean(plan)),
        _ => clean(&active.name),
    };
    let windows: Vec<&AccountLimitWindow> = account_wide_windows(active)
        .into_iter()
        .filter(|window| matches!(window.window_kind.as_str(), "rolling_5h" | "weekly"))
        .collect();
    let limited = windows.iter().any(|window| window.status == "limited");
    let parts: Vec<String> = windows
        .iter()
        .map(|window| {
            let used = if window.status == "limited" {
                "limited".to_string()
            } else {
                window
                    .used_percent
                    .map_or_else(|| UNKNOWN.to_string(), |used| format!("{used:.0}%"))
            };
            let mut part = format!("{} {used}", short_window_name(&window.window_kind));
            if let Some(at) = window.reset_at_ms.filter(|at| *at > now_ms) {
                part.push_str(&format!(", resets {}", duration(at - now_ms)));
            }
            part
        })
        .collect();
    Some(CostPopupAccount {
        account,
        limits: (!parts.is_empty()).then(|| CostPopupLimits {
            text: parts.join(" \u{b7} "),
            limited,
        }),
    })
}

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

    /// M16 (SVSB-AREQ17): the cost popup's account rows in every state: no
    /// account named yet, no hub, the first answer awaited, no answer at
    /// all, the hub not listing the account, the two windows with their use
    /// and resets, a limited window (in the error color), and the last answer
    /// kept after a failure.
    #[test]
    fn the_cost_popup_names_the_account_and_its_limits_in_every_state() {
        let served = |windows: Vec<AccountLimitWindow>| {
            let mut list: AccountLimitsList =
                serde_json::from_value(serde_json::json!({"now_ms": NOW, "accounts": []}))
                    .expect("a list");
            list.accounts.push(account(windows, None));
            Some(Arc::new(list))
        };
        let view = |list, list_error| AccountView {
            list,
            list_error,
            ..AccountView::default()
        };
        let row = |account: &str, view: &AccountView, source: bool| {
            cost_popup_account(Some(account), view, source, NOW)
        };
        let limits = |text: &str, limited: bool| {
            Some(CostPopupLimits {
                text: text.to_string(),
                limited,
            })
        };
        assert_eq!(
            cost_popup_account(None, &AccountView::default(), true, NOW),
            None
        );
        assert_eq!(
            row("work", &AccountView::default(), false),
            Some(CostPopupAccount {
                account: "work".to_string(),
                limits: None
            }),
            "no hub: the account alone"
        );
        assert_eq!(
            row("work", &view(None, None), true).unwrap().limits,
            limits(CHECKING, false)
        );
        assert_eq!(
            row(
                "work",
                &view(None, Some(AccountSourceError::NoAnswer)),
                true
            )
            .unwrap()
            .limits,
            limits(UNKNOWN, false)
        );
        let both = served(vec![
            window("weekly", 18.0, Some(76 * 60 * MIN)),
            window("rolling_5h", 42.4, Some(100 * MIN)),
        ]);
        let answered = row("work", &view(both.clone(), None), true).unwrap();
        assert_eq!(answered.account, "work \u{b7} max_20x");
        let expected = format!(
            "5h 42%, resets {} \u{b7} week 18%, resets {}",
            duration(100 * MIN),
            duration(76 * 60 * MIN)
        );
        assert_eq!(answered.limits, limits(&expected, false));
        // A failure after an answer keeps it.
        assert_eq!(
            row(
                "work",
                &view(both, Some(AccountSourceError::Http(503))),
                true
            ),
            Some(answered)
        );
        assert_eq!(
            row("nobody", &view(served(vec![]), None), true).unwrap().limits,
            limits(UNKNOWN, false),
            "the hub lists no such account"
        );
        let mut limited = window("rolling_5h", 100.0, Some(70 * MIN));
        limited.status = "limited".to_string();
        let limited_row = row("work", &view(served(vec![limited]), None), true).unwrap();
        assert_eq!(
            limited_row.limits,
            limits(&format!("5h limited, resets {}", duration(70 * MIN)), true)
        );
        // A daily window is left to the account popup; with neither window
        // there is no Limits row.
        assert_eq!(
            row(
                "work",
                &view(served(vec![window("daily", 5.0, None)]), None),
                true
            )
            .unwrap()
            .limits,
            None
        );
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

#[cfg(test)]
mod pacing_tests {
    //! The poll's pacing (RA-M11) through the real `RestAccountSource` and
    //! `RestClient`, against a real local HTTP server (axum) that plays the
    //! hub. The poll's clock and its random source are injected
    //! ([`AccountModel::tick_at`], [`AccountModel::set_random_seed`]): the
    //! test moves the clock past each due poll instead of sleeping through
    //! it, and only waits, briefly, for the hub's real answer to arrive.

    use super::*;
    use std::sync::atomic::AtomicUsize;

    use axum::Router;
    use axum::http::StatusCode;
    use axum::http::header::RETRY_AFTER;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;

    const SESSION: &str = "s-1";

    /// A local hub whose account-limits route answers its `n`th request
    /// (from 1) with `script(n)`; the number of requests it answered.
    async fn hub(script: fn(usize) -> Response) -> (ah_rest_client::RestClient, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/api/v1/account-limits",
            get(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                async move { script(n) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        let client = ah_rest_client::RestClient::from_url(
            &format!("http://{addr}"),
            ah_rest_client::AuthConfig::default(),
        )
        .expect("client");
        (client, hits)
    }

    fn served() -> Response {
        axum::Json(serde_json::json!({"now_ms": 0, "accounts": []})).into_response()
    }

    fn model(client: ah_rest_client::RestClient, seed: u64) -> AccountModel {
        let mut model = AccountModel::default();
        model.set_source(RestAccountSource::new(client, SESSION));
        model.set_random_seed(seed);
        model
    }

    /// Moves the poll's clock to `at`, which is past the due poll, and waits
    /// for the hub's answer: the wait the answer chose, as the next tick
    /// schedules it.
    async fn poll_at(model: &AccountModel, at: Instant) -> Duration {
        let asked = model.asks();
        model.tick_at(true, 0, at);
        assert_eq!(model.asks(), asked + 1, "the poll was due at {at:?}");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            model.tick_at(true, 0, at);
            if let Some(wait) = model.next_poll_in(at) {
                return wait;
            }
            assert!(Instant::now() < deadline, "the hub never answered the poll");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_failing_hub_slows_the_account_poll() {
        fn script(n: usize) -> Response {
            match n {
                1 => (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "50")]).into_response(),
                2..=6 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                _ => served(),
            }
        }
        let (client, hits) = hub(script).await;
        let model = model(client, 7);
        let mut now = Instant::now();
        model.tick_at(true, 0, now);
        let first = model.next_poll_in(now).expect("the first poll is scheduled");
        assert!(
            first <= POLL_INTERVAL,
            "the first poll within the interval: {first:?}"
        );
        assert_eq!(model.asks(), 0, "the first poll is not made at once");

        now += first;
        let after_retry_after = poll_at(&model, now).await;
        assert!(
            after_retry_after >= Duration::from_secs(50),
            "{after_retry_after:?}"
        );

        // Failing: never sooner than the interval's lower bound, never later
        // than the cap, and longer than the interval's upper bound once the
        // backoff has grown.
        let mut failing = Vec::new();
        for _ in 0..5 {
            now += model.next_poll_in(now).expect("scheduled");
            let wait = poll_at(&model, now).await;
            assert!(
                (Duration::from_secs(24)..=Duration::from_secs(120)).contains(&wait),
                "{wait:?}"
            );
            failing.push(wait);
        }
        assert!(
            failing.iter().any(|wait| *wait > Duration::from_secs(36)),
            "the poll never backed off past the interval: {failing:?}"
        );

        // An answer puts it back on the jittered interval.
        now += model.next_poll_in(now).expect("scheduled");
        let answered = poll_at(&model, now).await;
        assert!(
            (Duration::from_secs(24)..=Duration::from_secs(36)).contains(&answered),
            "{answered:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 7);
        assert!(model.view().list.is_some(), "the answer is kept");
    }

    #[tokio::test]
    async fn first_polls_of_many_viewers_spread_over_the_period() {
        // No poll is made: only the first tick of each viewer, which
        // schedules its first poll.
        let (client, hits) = hub(|_| served()).await;
        let now = Instant::now();
        let mut buckets = [0usize; 30];
        for seed in 0..200 {
            let model = model(client.clone(), seed);
            model.tick_at(true, 0, now);
            let first = model.next_poll_in(now).expect("scheduled");
            assert!(first <= POLL_INTERVAL, "{first:?}");
            buckets[(first.as_secs() as usize).min(29)] += 1;
        }
        // 200 viewers over 30 s average 6.7 a second; a uniform spread
        // varies by about the square root of that, a burst does not.
        let peak = *buckets.iter().max().expect("buckets");
        assert!(peak <= 17, "the first polls bunch up: {buckets:?}");
        assert!(
            buckets.iter().filter(|count| **count > 0).count() >= 28,
            "{buckets:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
}

#[cfg(test)]
mod feed_tests {
    //! The model over a stream-fed source (RA-M3): it takes pushed lists as
    //! its answers and does not poll while the source is fed, polls on the
    //! source's interval when it falls back, and tells a viewer's loop when to
    //! look (`answers`, `next_look_at`).
    //!
    //! # Mocks
    //!
    //! `FedSource` stands in for the daemon's relay source
    //! (`ah-cli`'s `daemon_account_source.rs`, tested there against a real
    //! daemon and hub): the property here is the model's reaction to the
    //! states a stream-fed source reports, which the test drives through a
    //! `watch` channel, and the number of polls it makes, which the stand-in
    //! counts. The poll's clock is injected (`tick_at`).

    use super::*;
    use tokio::sync::watch;

    struct FedSource {
        states: watch::Receiver<SourceState>,
        polls: AtomicUsize,
        /// The first poll's spread it names (the daemon source's fallback
        /// names 3 s), or none.
        first_spread: Option<Duration>,
    }

    fn list(now_ms: i64) -> AccountLimitsList {
        serde_json::from_value(serde_json::json!({"now_ms": now_ms, "accounts": []}))
            .expect("a list")
    }

    impl AccountSource for FedSource {
        fn limits(&self) -> BoxFuture<'static, Result<AccountLimitsList, AccountSourceError>> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(list(7)) })
        }
        fn alternates(
            &self,
            _: &str,
        ) -> BoxFuture<'static, Result<AccountPickerItems, AccountSourceError>> {
            Box::pin(async { Err(AccountSourceError::NoAnswer) })
        }
        fn plan_worth(&self) -> BoxFuture<'static, Result<PlanWorthList, AccountSourceError>> {
            Box::pin(async { Err(AccountSourceError::NoAnswer) })
        }
        fn switch(
            &self,
            _: AccountSwitchRequest,
        ) -> BoxFuture<'static, Result<AccountSwitchResponse, AccountSwitchClientError>> {
            unreachable!("the tests switch nothing")
        }
        fn live(&self) -> Option<BoxStream<'static, SourceState>> {
            Some(Box::pin(futures::stream::unfold(
                (self.states.clone(), true),
                |(mut states, first)| async move {
                    if !first && states.changed().await.is_err() {
                        return None;
                    }
                    let state = states.borrow_and_update().clone();
                    Some((state, (states, false)))
                },
            )))
        }
        fn poll_interval(&self) -> Option<Duration> {
            Some(Duration::from_secs(300))
        }
        fn first_poll_spread(&self) -> Option<Duration> {
            self.first_spread
        }
    }

    fn fed(start: SourceState) -> (AccountModel, Arc<FedSource>, watch::Sender<SourceState>) {
        fed_with(start, None)
    }

    fn fed_with(
        start: SourceState,
        first_spread: Option<Duration>,
    ) -> (AccountModel, Arc<FedSource>, watch::Sender<SourceState>) {
        let (tx, rx) = watch::channel(start);
        let source = Arc::new(FedSource {
            states: rx,
            polls: AtomicUsize::new(0),
            first_spread,
        });
        let mut model = AccountModel::default();
        model.set_source(source.clone());
        model.set_random_seed(3);
        (model, source, tx)
    }

    /// Waits for the model's change signal, bounded.
    async fn arrived(model: &AccountModel) {
        tokio::time::timeout(Duration::from_secs(10), model.answers().arrived())
            .await
            .expect("the model was told of the change");
    }

    #[tokio::test]
    async fn a_fed_source_is_never_polled_and_its_lists_are_the_answers() {
        let (model, source, tx) = fed(SourceState::Pushed(None));
        let mut now = Instant::now();
        model.tick_at(true, 0, now);
        arrived(&model).await;
        assert!(model.changed());
        assert_eq!(
            model.next_look_at(true, 0, now),
            None,
            "fed, and nothing to count down: nothing timed"
        );

        tx.send_replace(SourceState::Pushed(Some(Arc::new(list(42)))));
        arrived(&model).await;
        assert!(model.tick_at(true, 0, now), "a pushed list redraws");
        assert_eq!(model.view().list.expect("the pushed list").now_ms, 42);

        // An hour of ticks: the minute boundary is the only timed look, and
        // nothing is polled.
        for minute in 0..60 {
            let now_ms = minute * 60_000 + 15_000;
            assert_eq!(
                model.next_look_at(true, now_ms, now),
                Some(Duration::from_secs(45)),
                "the countdown's next minute"
            );
            now += Duration::from_secs(60);
            model.tick_at(true, u64::try_from(now_ms).expect("ms"), now);
        }
        assert_eq!(
            source.polls.load(Ordering::SeqCst),
            0,
            "a fed source is not polled"
        );
        assert_eq!(model.asks(), 0);
    }

    /// issues/2026-12-03-a-launch-without-a-daemon-relay-shows-no-runway-for-
    /// up-to-five-minutes.org: a launch whose source polls every 5 minutes
    /// (no daemon relay) and names a 3 s first spread reads ONCE within 3 s of
    /// the launch, so the runway shows at once, and not again before the
    /// 5-minute cadence: one hub read before its first periodic poll, no
    /// read added.
    #[tokio::test]
    async fn a_launch_on_the_hub_fallback_reads_once_at_launch_then_keeps_the_cadence() {
        let (model, source, _tx) = fed_with(SourceState::Poll, Some(Duration::from_secs(3)));
        let mut now = Instant::now();
        model.tick_at(true, 0, now);
        let deadline = Instant::now() + Duration::from_secs(10);
        while model.next_poll_in(now).is_none() {
            assert!(Instant::now() < deadline, "no first read was scheduled");
            tokio::time::sleep(Duration::from_millis(5)).await;
            model.tick_at(true, 0, now);
        }
        let first = model.next_poll_in(now).expect("the first read is scheduled");
        assert!(
            first <= Duration::from_secs(3),
            "the launch's read comes within 3 s, not within the 5 minutes: {first:?}"
        );

        now += first;
        model.tick_at(true, 0, now);
        let deadline = Instant::now() + Duration::from_secs(10);
        while source.polls.load(Ordering::SeqCst) == 0 || model.next_poll_in(now).is_none() {
            assert!(Instant::now() < deadline, "the first read was not made");
            tokio::time::sleep(Duration::from_millis(5)).await;
            model.tick_at(true, 0, now);
        }
        assert_eq!(source.polls.load(Ordering::SeqCst), 1, "one read at launch");
        assert_eq!(model.view().list.expect("the launch's answer").now_ms, 7);
        let next = model.next_poll_in(now).expect("the next poll");
        assert!(
            (Duration::from_secs(240)..=Duration::from_secs(360)).contains(&next),
            "then the 5-minute cadence, ±20 %: {next:?}"
        );
        // Four minutes of ticks: no second read before the cadence's.
        for _ in 0..24 {
            now += Duration::from_secs(10);
            model.tick_at(true, 0, now);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            source.polls.load(Ordering::SeqCst),
            1,
            "at most one read before the first periodic poll"
        );
    }

    #[tokio::test]
    async fn a_source_that_falls_back_is_polled_on_its_own_interval() {
        let (model, source, tx) = fed(SourceState::Pushed(Some(Arc::new(list(1)))));
        let mut now = Instant::now();
        model.tick_at(true, 0, now);
        arrived(&model).await;
        model.changed();

        tx.send_replace(SourceState::Poll);
        arrived(&model).await;
        assert_eq!(
            model.next_look_at(true, 0, now),
            Some(Duration::ZERO),
            "the fallback's first poll is for the next tick to schedule"
        );
        model.tick_at(true, 0, now);
        let wait = model.next_poll_in(now).expect("the fallback poll is scheduled");
        assert!(
            wait <= Duration::from_secs(300),
            "drawn within the source's interval: {wait:?}"
        );
        let look = model.next_look_at(true, 0, now).expect("a timed look");
        assert_eq!(
            look,
            wait.min(Duration::from_secs(60)),
            "the earlier of the poll and the minute"
        );

        now += wait;
        model.tick_at(true, 0, now);
        let deadline = Instant::now() + Duration::from_secs(10);
        while source.polls.load(Ordering::SeqCst) == 0 || model.next_poll_in(now).is_none() {
            assert!(Instant::now() < deadline, "the poll was not made");
            tokio::time::sleep(Duration::from_millis(5)).await;
            model.tick_at(true, 0, now);
        }
        let next = model.next_poll_in(now).expect("the next poll");
        assert!(
            (Duration::from_secs(240)..=Duration::from_secs(360)).contains(&next),
            "the source's 5 minutes, ±20 %: {next:?}"
        );

        // Fed again: no more polls. (`arrived` can resolve on a wake the
        // poll's answer left, so the pushed list itself is waited for.)
        tx.send_replace(SourceState::Pushed(Some(Arc::new(list(2)))));
        let deadline = Instant::now() + Duration::from_secs(10);
        while model.view().list.map(|l| l.now_ms) != Some(2) {
            assert!(Instant::now() < deadline, "the pushed list never arrived");
            arrived(&model).await;
            model.changed();
        }
        let polls = source.polls.load(Ordering::SeqCst);
        for _ in 0..10 {
            now += Duration::from_secs(600);
            model.tick_at(true, 0, now);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            source.polls.load(Ordering::SeqCst),
            polls,
            "fed again, not polled"
        );
    }

    #[tokio::test]
    async fn a_change_before_the_loop_waits_is_not_lost() {
        let model = AccountModel::default();
        model.changed.set();
        tokio::time::timeout(Duration::from_secs(1), model.answers().arrived())
            .await
            .expect("already set: resolves at once");
        assert!(model.changed());
    }
}
