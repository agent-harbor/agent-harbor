// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The passive agent-output collector: the agents' limit messages, read from
//! session output in the device daemon (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 3: agent output"; milestone AL19b of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! **The hook.** [`AgentLimitMessageObserver`] is a
//! [`SessionEventObserver`]: the session store calls it for every event it
//! has stored and is publishing (`SessionEventObservers::notify` in
//! [`crate::models`], after the durable write and the `events.ahr` append of
//! [`crate::ahr_events`]). `DefaultServerDependencies` registers it on the
//! daemon's session store beside the cache-warmth tracker, when the server is
//! a device daemon (it has an `account_limits_device_id`) and not the hosted
//! plane, whose logins hold no grant on the account-limit tables.
//!
//! **What it reads.** Only the agent's own output: a `log` event without a
//! tool execution id (an agent message, or the agent process's output) and
//! an `error` event. Tool output (a command's chunks carry its execution id),
//! thoughts, tool calls and every other event are never looked at. The
//! observer runs a cheap anchor test on the publishing task
//! ([`ah_account_limits::text::may_hold_limit_message`]) and copies nothing
//! else; a candidate goes to the observer's one worker task, in order,
//! through a bounded queue the publishing task never waits on
//! ([`MAX_PENDING_CANDIDATES`]; a candidate beyond it is dropped).
//!
//! **What it records.** The worker reads the candidate with
//! [`ah_account_limits::text::parse_agent_limit_message`] for the session's
//! agent and version, at the clock of the event's time. A reading is
//! recorded as an `agent_output` observation (status `limited`, the reset,
//! nothing else) for the account the session's ledger shows **at the
//! event's time**: the last entry of the session row's account lineage bound
//! at or before it (the row's `associated_account` when it has no lineage).
//! An account the proxy failed over to after the message is therefore never
//! blamed for it. A session the daemon holds no row for (a direct
//! `ah <agent>` launch registers only its recording), or one with no bound
//! account, records nothing. A repeated message of the same window and reset
//! within [`REPEAT_WINDOW_MS`] adds no second observation.
//!
//! **Drift.** An anchored message that does not parse is drift. It is
//! reported only through the operator's opt-in breakage path (milestone
//! AL22): only while the daemon outbox's consent gate is on is an event
//! built, from identifiers alone (the surface, the pattern id, the field
//! class), and counted in the outbox.
//!
//! **Privacy.** Neither the message nor any part of it is stored, logged or
//! reported: log lines name the surface, the pattern and the outcome only,
//! and an observation holds the parsed window fields.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use ah_account_limits::breakage::{Breakage, ReportLimiter};
use ah_account_limits::text::{
    AgentLimitMessage, MessageClock, MessageWindow, may_hold_limit_message,
    parse_agent_limit_message,
};
use ah_account_limits::{LimitSource, WindowKind, WindowStatus, account_id};
use ah_domain_types::{AgentSoftware, SessionAccountAffinity};
use ah_local_db::{AccountLimitStore, Database, TenantContext};
use ah_rest_api_contract::SessionEvent;
use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use super::breakage::BreakageOutbox;
use crate::models::{SessionEventObserver, SessionStore};

/// A message repeated within this long, for the same window and reset, is
/// recorded once (an agent may print its limit on every retry).
pub const REPEAT_WINDOW_MS: i64 = 10 * 60 * 1000;

/// The most of one event's text the observer copies to its worker. A limit
/// message is a few lines; a longer event is the agent's prose.
pub const MAX_CANDIDATE_BYTES: usize = 16 * 1024;

/// The most candidates waiting for the worker. The publishing task never
/// waits for the worker: a candidate beyond this many is dropped (and
/// counted, [`AgentLimitMessageObserver::candidates_dropped`]), so a
/// session that prints its limit message in a loop while the database is
/// slow costs at most this many copies of at most [`MAX_CANDIDATE_BYTES`]
/// each, never an unbounded queue. A real limit message is printed a few
/// times; the repeat check records it once anyway.
pub const MAX_PENDING_CANDIDATES: usize = 256;

/// How far an event's own time may lie from the daemon's clock and still
/// date the reading; beyond it the reading is dated when it is processed.
const EVENT_TIME_TOLERANCE_PAST_MS: i64 = 24 * 60 * 60 * 1000;
const EVENT_TIME_TOLERANCE_FUTURE_MS: i64 = 60 * 1000;

/// The device id a server records agent output under, or `None` when
/// `DefaultServerDependencies` registers no observer: a server without a
/// device id (`ah server start`, which is no device and records no
/// observation of its own) and the hosted plane (`real_hosted`), whose
/// logins hold no grant on the account-limit tables.
pub fn observer_device_id(device_id: Option<&str>, real_hosted: bool) -> Option<String> {
    if real_hosted {
        return None;
    }
    device_id.map(str::trim).filter(|id| !id.is_empty()).map(str::to_string)
}

/// What the observer needs to know of a session.
#[derive(Debug, Clone, PartialEq)]
pub struct LedgerSession {
    /// The session's agent.
    pub agent: AgentSoftware,
    /// The agent's version as the session records it (a placeholder such as
    /// `latest` admits every pattern of the agent).
    pub version: String,
    /// The session's account binding and lineage.
    pub affinity: SessionAccountAffinity,
}

/// Where the observer looks a session up.
#[async_trait]
pub trait SessionLedger: Send + Sync {
    /// The session, or `None` when the daemon holds no row for it.
    async fn session(&self, session_id: &str) -> Option<LedgerSession>;
}

/// [`SessionLedger`] over the daemon's session store (the agent and version)
/// and its database (the row's account affinity), holding the store weakly:
/// the store holds the observer.
pub struct StoreLedger {
    store: Weak<dyn SessionStore>,
    database: Arc<Database>,
}

impl StoreLedger {
    /// The ledger of `store`'s sessions, whose rows are in `database`.
    pub fn new(store: &Arc<dyn SessionStore>, database: Arc<Database>) -> Self {
        Self {
            store: Arc::downgrade(store),
            database,
        }
    }
}

#[async_trait]
impl SessionLedger for StoreLedger {
    async fn session(&self, session_id: &str) -> Option<LedgerSession> {
        let store = self.store.upgrade()?;
        let session = match store.get_session(session_id).await {
            Ok(Some(internal)) => internal.session,
            Ok(None) => return None,
            Err(error) => {
                debug!(%session_id, %error, "agent output: could not read the session");
                return None;
            }
        };
        // A device daemon serves the default organization only.
        let tenant = TenantContext::default();
        let affinity = match ah_local_db::SessionStore::for_database(&self.database, &tenant)
            .account_affinity(session_id)
            .await
        {
            Ok(Some(affinity)) => affinity,
            Ok(None) => return None,
            Err(error) => {
                debug!(%session_id, %error, "agent output: could not read the session ledger");
                return None;
            }
        };
        Some(LedgerSession {
            agent: session.agent.agent.software,
            version: session.agent.agent.version.trim().to_string(),
            affinity,
        })
    }
}

/// The account `affinity` shows at `at_ms`: the last lineage entry bound at
/// or before it, or the bound account when the row has no lineage. `None`
/// before the first binding and on ambient credentials.
pub fn account_at(affinity: &SessionAccountAffinity, at_ms: u64) -> Option<&str> {
    if affinity.account_lineage.is_empty() {
        return affinity.associated_account.as_deref();
    }
    affinity
        .account_lineage
        .iter()
        .filter(|entry| entry.at_ms <= at_ms)
        .max_by_key(|entry| entry.at_ms)
        .map(|entry| entry.account.as_str())
}

/// The observation account id of a ledger account of an `agent` session:
/// a bare registry name (`work-a`) is the agent's; a qualified one
/// (`claude:work-a`) must be of the same agent. `None` for anything else
/// (a custom endpoint's `custom:` account).
pub fn ledger_account_id(agent: AgentSoftware, account: &str) -> Option<String> {
    let account = account.trim();
    if account.is_empty() {
        return None;
    }
    match account.split_once(':') {
        None => Some(account_id(agent, account)),
        Some((prefix, name)) if prefix == agent.cli_arg() && !name.is_empty() => {
            Some(account.to_string())
        }
        Some(_) => None,
    }
}

/// The clock a message is read at.
pub trait MessageClockSource: Send + Sync {
    /// The daemon's clock now, Unix milliseconds.
    fn now_ms(&self) -> i64;
    /// The clock at `at_ms` in the zone the session's agent runs in.
    fn clock_at(&self, at_ms: i64) -> MessageClock;
}

/// The host's local zone: the agents a daemon starts inherit it. The offset
/// is chrono's `Local` at the event's time (which honours `TZ`); the zone's
/// name is `TZ` when set, else the system zone
/// (<https://docs.rs/iana-time-zone>), so that a message naming its zone can
/// be checked against it.
pub struct LocalMessageClock;

impl MessageClockSource for LocalMessageClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn clock_at(&self, at_ms: i64) -> MessageClock {
        use chrono::{Offset as _, TimeZone as _};
        let offset_minutes = chrono::Local
            .timestamp_millis_opt(at_ms)
            .single()
            .map(|time| time.offset().fix().local_minus_utc() / 60)
            .unwrap_or(0);
        let zone_name = std::env::var("TZ")
            .ok()
            .map(|zone| zone.trim_start_matches(':').to_string())
            .filter(|zone| !zone.is_empty())
            .or_else(|| iana_time_zone::get_timezone().ok());
        MessageClock {
            now_ms: at_ms,
            utc_offset_minutes: offset_minutes,
            zone_name,
        }
    }
}

/// Everything the observer needs, injected by `DefaultServerDependencies`
/// (or a test).
pub struct ObserverDeps {
    /// The daemon database the observations are stored in.
    pub database: Arc<Database>,
    /// The organization whose store rows are written.
    pub org_id: String,
    /// This device.
    pub device_id: String,
    /// The clock.
    pub clock: Arc<dyn MessageClockSource>,
    /// The daemon's breakage outbox, behind its consent gate; `None` reports
    /// nothing.
    pub breakage: Option<Arc<dyn BreakageOutbox>>,
}

/// A window the observer recorded: `(account_id, window_kind, scope)`.
type RecordedWindow = (String, WindowKind, String);

enum Command {
    Candidate {
        session_id: String,
        text: String,
        at_ms: Option<i64>,
    },
    Barrier(oneshot::Sender<()>),
}

/// The passive agent-output collector (module docs).
#[derive(Clone)]
pub struct AgentLimitMessageObserver {
    inner: Arc<Inner>,
}

struct Inner {
    deps: ObserverDeps,
    ledger: RwLock<Option<Arc<dyn SessionLedger>>>,
    sender: mpsc::Sender<Command>,
    receiver: Mutex<Option<mpsc::Receiver<Command>>>,
    /// The last recorded reset of each window, and when it was recorded.
    recorded_windows: Mutex<HashMap<RecordedWindow, (i64, i64)>>,
    limiter: Mutex<ReportLimiter>,
    recorded: AtomicU64,
    reported: AtomicU64,
    dropped: AtomicU64,
}

impl AgentLimitMessageObserver {
    /// An observer over `deps`. It reads sessions through the ledger
    /// [`Self::watch_store`] or [`Self::use_ledger`] installs.
    pub fn new(deps: ObserverDeps) -> Self {
        let (sender, receiver) = mpsc::channel(MAX_PENDING_CANDIDATES);
        Self {
            inner: Arc::new(Inner {
                deps,
                ledger: RwLock::new(None),
                sender,
                receiver: Mutex::new(Some(receiver)),
                recorded_windows: Mutex::new(HashMap::new()),
                limiter: Mutex::new(ReportLimiter::new()),
                recorded: AtomicU64::new(0),
                reported: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
            }),
        }
    }

    /// Watch `store`: every event it publishes reaches the observer, and its
    /// sessions are looked up through it ([`StoreLedger`]). Returns whether
    /// the store supports observers.
    pub fn watch_store(&self, store: &Arc<dyn SessionStore>) -> bool {
        self.use_ledger(Arc::new(StoreLedger::new(
            store,
            Arc::clone(&self.inner.deps.database),
        )));
        store.add_event_observer(Arc::new(self.clone()) as Arc<dyn SessionEventObserver>)
    }

    /// Look sessions up through `ledger`.
    pub fn use_ledger(&self, ledger: Arc<dyn SessionLedger>) {
        *self.inner.ledger.write().unwrap_or_else(|poison| poison.into_inner()) = Some(ledger);
    }

    /// Hand the observer `event` of `session_id`, as the store does.
    pub fn observe_event(&self, session_id: &str, event: &SessionEvent) {
        let text = match event {
            SessionEvent::Log(log) if log.tool_execution_id.is_none() => &log.message,
            SessionEvent::Error(error) => &error.message,
            _ => return,
        };
        let text = String::from_utf8_lossy(text);
        if !may_hold_limit_message(&text) {
            return;
        }
        let text = truncate_at_char_boundary(&text, MAX_CANDIDATE_BYTES);
        self.ensure_worker();
        // Never wait on the publishing task: a full queue drops the
        // candidate. A closed one cannot happen while `inner` holds the
        // sender (the worker ends only when the observer is dropped).
        if self
            .inner
            .sender
            .try_send(Command::Candidate {
                session_id: session_id.to_string(),
                text,
                at_ms: event_time_ms(event.timestamp()),
            })
            .is_err()
        {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            debug!("agent output: the worker is behind; a candidate was dropped");
        }
    }

    /// Resolve once every event handed over before has been handled (tests
    /// use it instead of sleeping).
    pub async fn settled(&self) {
        let (done, wait) = oneshot::channel();
        self.ensure_worker();
        if self.inner.sender.send(Command::Barrier(done)).await.is_ok() {
            let _ = wait.await;
        }
    }

    /// How many observations were recorded.
    pub fn observations_recorded(&self) -> u64 {
        self.inner.recorded.load(Ordering::Relaxed)
    }

    /// How many drift events were counted in the outbox.
    pub fn drifts_reported(&self) -> u64 {
        self.inner.reported.load(Ordering::Relaxed)
    }

    /// How many candidates were dropped because the worker was
    /// [`MAX_PENDING_CANDIDATES`] behind.
    pub fn candidates_dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// Start the worker once, inside the current tokio runtime. Outside one
    /// the commands wait for the first call from inside one.
    fn ensure_worker(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let receiver = self.inner.receiver.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(receiver) = receiver {
            runtime.spawn(run_worker(Arc::downgrade(&self.inner), receiver));
        }
    }
}

impl SessionEventObserver for AgentLimitMessageObserver {
    fn observe(&self, session_id: &str, event: &SessionEvent) {
        self.observe_event(session_id, event);
    }
}

/// The worker: one candidate at a time, in publication order. It holds the
/// observer weakly and ends when the observer is dropped (its sender with
/// it).
async fn run_worker(inner: Weak<Inner>, mut receiver: mpsc::Receiver<Command>) {
    while let Some(command) = receiver.recv().await {
        match command {
            Command::Barrier(done) => {
                let _ = done.send(());
            }
            Command::Candidate {
                session_id,
                text,
                at_ms,
            } => {
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                inner.handle(&session_id, &text, at_ms).await;
            }
        }
    }
}

impl Inner {
    async fn handle(&self, session_id: &str, text: &str, at_ms: Option<i64>) {
        let ledger = self.ledger.read().unwrap_or_else(|poison| poison.into_inner()).clone();
        let Some(ledger) = ledger else {
            return;
        };
        let Some(session) = ledger.session(session_id).await else {
            return;
        };
        let now_ms = self.deps.clock.now_ms();
        // The reading is dated by the event, unless the event's time is
        // implausible for a message printed just now.
        let observed_at_ms = at_ms
            .filter(|at| {
                *at >= now_ms - EVENT_TIME_TOLERANCE_PAST_MS
                    && *at <= now_ms + EVENT_TIME_TOLERANCE_FUTURE_MS
            })
            .unwrap_or(now_ms);
        let clock = self.deps.clock.clock_at(observed_at_ms);
        let version = Some(session.version.as_str()).filter(|version| !version.is_empty());
        let Some(message) = parse_agent_limit_message(session.agent, version, text, &clock) else {
            return;
        };
        let surface = message.surface();
        match message {
            AgentLimitMessage::Limited {
                variant, window, ..
            } => {
                let Some(account) = account_at(&session.affinity, observed_at_ms as u64)
                    .and_then(|account| ledger_account_id(session.agent, account))
                else {
                    debug!(
                        surface = surface.id(),
                        variant,
                        "agent output: a limit message, but no account is bound to the session"
                    );
                    return;
                };
                let key = (account.clone(), window.window_kind, window.scope.clone());
                {
                    let mut recorded =
                        self.recorded_windows.lock().unwrap_or_else(|poison| poison.into_inner());
                    if let Some((reset, at)) = recorded.get(&key) {
                        if *reset == window.reset_at_ms
                            && (observed_at_ms - at).abs() < REPEAT_WINDOW_MS
                        {
                            return;
                        }
                    }
                    recorded.insert(key, (window.reset_at_ms, observed_at_ms));
                }
                if self.shortens_a_recorded_limit(&account, &window, observed_at_ms).await {
                    debug!(
                        surface = surface.id(),
                        variant,
                        "agent output: a limit message names an earlier reset than the one \
                         recorded; kept the recorded one"
                    );
                    return;
                }
                let observation = window.into_observation(
                    &account,
                    session.agent.cli_arg(),
                    &self.deps.device_id,
                    observed_at_ms,
                    surface,
                );
                match AccountLimitStore::for_database(&self.deps.database)
                    .record_observation(&self.deps.org_id, &observation, None, now_ms)
                    .await
                {
                    Ok(_) => {
                        self.recorded.fetch_add(1, Ordering::Relaxed);
                        debug!(
                            surface = surface.id(),
                            variant, "agent output: a limit message was recorded"
                        );
                    }
                    Err(error) => {
                        debug!(%error, surface = surface.id(), "agent output: a limit message was not recorded");
                    }
                }
            }
            AgentLimitMessage::NoReading { variant, .. } => {
                debug!(
                    surface = surface.id(),
                    variant, "agent output: a limit message without a window to record"
                );
            }
            drift @ AgentLimitMessage::Drift { .. } => {
                if let Some(breakage) = drift.breakage() {
                    self.report(breakage, version.map(str::to_string), now_ms).await;
                }
            }
        }
    }

    /// Whether recording `window` for `account` would move the window's
    /// reset earlier: its latest row (from any source) is still limited at
    /// `observed_at_ms` and resets after `window` does.
    ///
    /// A limit message is the least trusted reading of a window: the agent
    /// can print the same words itself. The merge rule lets the newest
    /// limited reading win, so recording an earlier reset over a later one
    /// (a provider's header, or an earlier message) would show the account
    /// available before it is, and selection would send it a request the
    /// provider refuses. Keeping the later reset is the conservative choice:
    /// a real message never names an earlier reset of the instance a fresher
    /// source already saw limited. A limited row without a reset (a 429
    /// without reset headers) is not shortened by a reset: the message is
    /// what dates it. A store error records the message as usual.
    async fn shortens_a_recorded_limit(
        &self,
        account: &str,
        window: &MessageWindow,
        observed_at_ms: i64,
    ) -> bool {
        let rows = match AccountLimitStore::for_database(&self.deps.database)
            .latest_windows(&self.deps.org_id, Some(account))
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                debug!(%error, "agent output: could not read the recorded windows");
                return false;
            }
        };
        rows.iter().map(|row| &row.values).any(|values| {
            values.window_kind == window.window_kind
                && values.scope == window.scope
                && values.status == WindowStatus::Limited
                && values.reset_at_ms.is_some_and(|reset_at_ms| {
                    reset_at_ms > observed_at_ms && reset_at_ms > window.reset_at_ms
                })
        })
    }

    /// Count `breakage` in the outbox when the consent gate says reporting
    /// is on; build nothing otherwise.
    async fn report(&self, breakage: Breakage, version: Option<String>, now_ms: i64) {
        let Some(outbox) = self.deps.breakage.clone() else {
            return;
        };
        let gate = Arc::clone(&outbox);
        // The gate resolves the configuration files: off the async workers.
        let Ok(Some(subsystems)) = tokio::task::spawn_blocking(move || gate.reporting()).await
        else {
            return;
        };
        let event = match breakage.event(LimitSource::AgentOutput, version.as_deref()) {
            Ok(event) => event,
            Err(error) => {
                debug!(%error, surface = breakage.surface(), "agent output: no breakage event");
                return;
            }
        };
        let admitted = self
            .limiter
            .lock()
            .map(|mut limiter| limiter.admit(&event, now_ms))
            .unwrap_or(false);
        if !admitted {
            return;
        }
        outbox.record(&event, &subsystems);
        self.reported.fetch_add(1, Ordering::Relaxed);
        debug!(
            surface = event.surface(),
            variant = event.variant(),
            error_class = event.error_class().as_str(),
            "agent output: a limit message drift was counted in the outbox"
        );
    }
}

/// An event's timestamp (seconds or milliseconds on the wire) in
/// milliseconds.
fn event_time_ms(timestamp: u64) -> Option<i64> {
    crate::handlers::sessions::event_timestamp_to_datetime(timestamp)
        .map(|time| time.timestamp_millis())
}

/// At most `max` bytes of `text`, cut at a character boundary.
fn truncate_at_char_boundary(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::AccountLineageReason;

    #[test]
    fn the_ledger_account_is_the_one_bound_at_the_time() {
        let mut affinity = SessionAccountAffinity::default();
        assert_eq!(account_at(&affinity, 5), None, "ambient credentials");
        affinity.bind("work-a", None, AccountLineageReason::Initial, 1_000);
        affinity.switch_to("work-b", None, AccountLineageReason::RateLimit, 2_000);
        assert_eq!(account_at(&affinity, 999), None, "before the first binding");
        assert_eq!(account_at(&affinity, 1_000), Some("work-a"));
        assert_eq!(account_at(&affinity, 1_999), Some("work-a"));
        assert_eq!(account_at(&affinity, 2_000), Some("work-b"));
        // A row bound without a lineage.
        let bound = SessionAccountAffinity {
            associated_account: Some("work-c".into()),
            ..SessionAccountAffinity::default()
        };
        assert_eq!(account_at(&bound, 0), Some("work-c"));
    }

    #[test]
    fn ledger_accounts_name_the_session_agent() {
        assert_eq!(
            ledger_account_id(AgentSoftware::Claude, "work-a").as_deref(),
            Some("claude:work-a")
        );
        assert_eq!(
            ledger_account_id(AgentSoftware::Claude, "claude:work-a").as_deref(),
            Some("claude:work-a")
        );
        assert_eq!(
            ledger_account_id(AgentSoftware::Claude, "codex:work-a"),
            None
        );
        assert_eq!(
            ledger_account_id(AgentSoftware::Codex, "custom:home-llm"),
            None
        );
        assert_eq!(ledger_account_id(AgentSoftware::Codex, " "), None);
    }

    /// Only a device daemon registers the observer: one with a device id,
    /// never the hosted plane, even when a hosted configuration carries one.
    #[test]
    fn only_a_device_daemon_registers_the_observer() {
        assert_eq!(
            observer_device_id(Some("dev-al19b"), false).as_deref(),
            Some("dev-al19b")
        );
        assert_eq!(observer_device_id(None, false), None, "ah server start");
        assert_eq!(observer_device_id(Some("  "), false), None);
        assert_eq!(observer_device_id(Some("dev-al19b"), true), None, "hosted");
        assert_eq!(observer_device_id(None, true), None);
    }

    #[test]
    fn candidates_are_bounded_at_a_character_boundary() {
        let text = "é".repeat(10);
        assert_eq!(truncate_at_char_boundary(&text, 5), "éé");
        assert_eq!(truncate_at_char_boundary("short", 16), "short");
    }
}
