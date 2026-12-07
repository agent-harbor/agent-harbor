// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account popup's limits from the device daemon's relay (RA-M3 of
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "The daemon's relay").
//!
//! Every session wrapper used to ask the hub for `GET /api/v1/account-limits`
//! every 30 s: about 600 requests a minute on the hub's busiest route
//! (hub-perf-lead, 2026-11-25). The daemon already relays that view, with one
//! upstream stream per distinct query however many local subscribers share it
//! (`ah-rest-server` `account_limits/relay.rs`). So a wrapper holds the
//! daemon's `GET /api/v1/account-limits/events` instead: the first frame is
//! the list, and the deltas keep it current. [`DaemonAccountSource::limits`]
//! answers from that copy, with no request at all.
//!
//! When the daemon cannot serve this launch's hub, the popup reads the hub
//! itself, as before ([`RestAccountSource`]), paced by its model. That is the
//! case when:
//!
//! * no daemon runs (the wrapper never starts one for this);
//! * its relay has no hub (`origin` `local_only`);
//! * the relay reads another hub than the launch's: the relay's hub is the
//!   configuration's `credentials.account-limits.sync-server`, while the
//!   popup's is the launch's vouching hub (`[llm-proxy] server`, else the
//!   login server), and the two need not agree ([`relay_hub_for_launch`]);
//! * the daemon refuses the wrapper's token (a `401` or `403`).
//!
//! A daemon that answers `429` or `503` is NOT a missing relay: falling back
//! would move the herd onto the hub, which is what RA-M3 removes. The feed
//! backs off and asks the daemon again, honouring `Retry-After`, and the
//! popup keeps the last list it had (ah-redundancy-audit, 2026-11-27).
//!
//! The account picker and the switch (`alternates`, `switch`) stay direct
//! calls to the hub: a user asks for them, nothing polls them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{
    AccountCredentialsUpdated, AccountLimitWindowUpdated, AccountLimitsList, AccountLimitsView,
    AccountPickerItems, AccountSwitchRequest, AccountSwitchResponse, PlanWorthList,
};
use ah_rest_client::AccountSwitchClientError;
use ah_tui::view_model::account_popup::{
    AccountSource, AccountSourceError, RestAccountSource, SourceState,
};
use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use tokio::sync::watch;

/// The relay's route (`ah-rest-server` `account_limits_routes`).
const EVENTS_PATH: &str = "api/v1/account-limits/events";

/// The largest SSE event the feed reads; the relay refuses hub answers above
/// 8 MiB, and an event is one account or the whole list.
const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

/// How long the relay may stay silent before the feed reconnects: it sends a
/// keep-alive every 15 s.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(45);

/// How often a feed that found no relay for this launch looks again: the
/// daemon may start, or the configuration change, during a long session.
pub const NO_RELAY_RECHECK: Duration = Duration::from_secs(600);

/// Which hub the daemon's relay serves, for a launch vouched for by
/// `launch_server`: the relay's catalog name when the configuration's
/// `credentials.account-limits.sync-server` resolves to the same server as
/// the launch's, `None` when it names none or another.
pub fn relay_hub_for_launch(
    launch_server: &str,
    config: &crate::config::ConfigResult,
) -> Option<String> {
    let ctx = crate::server_access::ServerAccessContext::from_config_result(config);
    let sync = crate::daemon::account_limits_sync::configured_sync_server(&ctx.user_config_path)
        .ok()
        .flatten()?;
    let url_of = |name: &str| {
        crate::server_access::resolve_server_access(name, &ctx)
            .ok()
            .map(|access| access.url.as_str().trim_end_matches('/').to_string())
    };
    (url_of(&sync)? == url_of(launch_server)?).then_some(sync)
}

/// The daemon's REST base and a UI token for it, minted over its control
/// socket; the token lives while `control` stays open.
pub struct DaemonEndpoint {
    /// The REST base URL, ending with `/`.
    pub base: String,
    /// The `AhUiToken` secret. Never logged.
    pub token: zeroize::Zeroizing<String>,
    /// The control connection the token is bound to.
    pub control: Option<ah_ipc::BoxedIpcStream>,
}

/// Why no daemon endpoint could be had.
#[derive(Debug)]
pub enum ConnectError {
    /// No daemon runs here (no PID file, no control socket, no REST).
    NoDaemon(String),
    /// A daemon runs but would not mint a token.
    Refused(String),
}

/// Reach the daemon that already runs, never starting one.
pub async fn connect_running_daemon() -> Result<DaemonEndpoint, ConnectError> {
    use crate::daemon::{resolve_active_pid_file_path, resolve_control_socket_path};
    let socket = resolve_control_socket_path(None);
    let mut control = ah_ipc::connect_trusted(&socket)
        .await
        .map_err(|error| ConnectError::NoDaemon(format!("control socket: {error}")))?;
    let pid_path = resolve_active_pid_file_path();
    let pid = ah_server::pidfile::read_pid_file(&pid_path)
        .map_err(|error| ConnectError::NoDaemon(format!("PID file: {error}")))?;
    let rest = pid
        .rest
        .ok_or_else(|| ConnectError::NoDaemon("the daemon serves no REST".to_string()))?;
    let base = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_path, &rest)
        .map_err(|error| ConnectError::NoDaemon(format!("REST endpoint: {error:#}")))?;
    let token = ah_server::rpc::client::request_ui_credential_on_stream(
        &mut control,
        ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
    )
    .await
    .map_err(ConnectError::Refused)?;
    Ok(DaemonEndpoint {
        base: format!("{}/", base.trim_end_matches('/')),
        token: zeroize::Zeroizing::new(token),
        control: Some(control),
    })
}

/// What the feed knows, as the source reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedState {
    /// Not connected yet.
    Starting,
    /// The relay serves this launch's hub; the list is current.
    Live(AccountLimitsList),
    /// The daemon is overloaded or the stream dropped: the feed asks the
    /// daemon again. The last list, when there was one, still stands.
    Retrying(Option<AccountLimitsList>),
    /// The daemon cannot serve this launch's hub (see the module docs): the
    /// popup reads the hub itself.
    NoRelay(String),
}

/// One frame of the relay's stream, as the feed applies it.
#[derive(Debug)]
enum Frame {
    View(AccountLimitsView),
    Snapshot(AccountLimitsList),
    Window(AccountLimitWindowUpdated),
    Credentials(AccountCredentialsUpdated),
    /// Events that do not change the popup's list (device status, refresh
    /// activity, the daemon's own sync events).
    Other,
}

fn decode(event: &str, data: &str) -> Result<Frame, serde_json::Error> {
    Ok(match event {
        "view" => Frame::View(serde_json::from_str(data)?),
        "snapshot" => Frame::Snapshot(serde_json::from_str(data)?),
        "window_updated" => Frame::Window(serde_json::from_str(data)?),
        "credentials_updated" => Frame::Credentials(serde_json::from_str(data)?),
        _ => Frame::Other,
    })
}

/// Apply a `window_updated` to `list` in place: the account's availability
/// and the one window (added when new), and its 5-hour limit when the event
/// carries one. False when the list does not hold the account: the caller
/// takes a fresh snapshot. The rules are the WebUI's
/// (`webui/shared/src/viewmodel/account-limits-vm.ts` `applyWindowUpdated`).
pub fn apply_window_updated(
    list: &mut AccountLimitsList,
    update: &AccountLimitWindowUpdated,
) -> bool {
    let Some(account) = list.accounts.iter_mut().find(|a| a.account_id == update.account_id) else {
        return false;
    };
    account.availability = update.availability.clone();
    let same = |w: &ah_rest_api_contract::AccountLimitWindow| {
        w.window_kind == update.window.window_kind && w.scope == update.window.scope
    };
    match account.windows.iter_mut().find(|w| same(w)) {
        Some(window) => *window = update.window.clone(),
        None => account.windows.push(update.window.clone()),
    }
    if let Some(limit) = &update.five_hour_limit {
        account.five_hour_limit = Some(limit.clone());
    }
    list.now_ms = update.now_ms;
    true
}

/// Apply a `credentials_updated` to `list` in place, as
/// [`apply_window_updated`]: the summary, the subscription view and the plan
/// are the event's, and an event without one drops it rather than keep a
/// stale one (`applyCredentialsUpdated`).
pub fn apply_credentials_updated(
    list: &mut AccountLimitsList,
    update: &AccountCredentialsUpdated,
) -> bool {
    let Some(account) = list.accounts.iter_mut().find(|a| a.account_id == update.account_id) else {
        return false;
    };
    account.signed_in = update.signed_in.clone();
    account.plan_tier = update.plan_tier.clone();
    account.availability = update.availability.clone();
    account.credentials = update.credentials.clone();
    account.credential_summary = update.credential_summary.clone();
    account.subscription = update.subscription.clone();
    account.plan = update.plan.clone();
    list.now_ms = update.now_ms;
    true
}

/// Whether `view` is a relay of `expected` (the launch's hub, by catalog
/// name): `Err` with the reason when it is not.
fn relays(view: Option<&AccountLimitsView>, expected: &str) -> Result<(), String> {
    let Some(view) = view else {
        return Err("the daemon's list says nothing of its origin".to_string());
    };
    if view.origin == "local_only" {
        return Err("the daemon relays no hub (local_only)".to_string());
    }
    match view.hub.as_deref() {
        Some(hub) if hub == expected => Ok(()),
        Some(hub) => Err(format!(
            "the daemon relays {hub}, not this launch's {expected}"
        )),
        None => Err("the daemon's view names no hub".to_string()),
    }
}

/// The waits of a feed between attempts, so tests and RA-M11's pacing can
/// set them. `overloaded` is for a `429`/`503` (with its `Retry-After`),
/// `dropped` for a stream that ended or failed, `no_relay` before looking
/// again for a relay.
pub trait FeedPacing: Send + 'static {
    /// After a `429` or `503`.
    fn overloaded(&mut self, retry_after: Option<Duration>) -> Duration;
    /// After the stream ended or failed.
    fn dropped(&mut self) -> Duration;
    /// The stream delivered a frame: the next failure starts the backoff over.
    fn progressed(&mut self);
    /// Before looking for a relay again.
    fn no_relay(&mut self) -> Duration;
}

/// The fleet's stream pacing ([`ah_rest_client::herd::StreamPacer`], RA-M11):
/// an overloaded daemon is asked again after a full-jitter backoff from 1 s
/// up to a minute, never sooner than its `Retry-After`; a stream that ends
/// is reopened after 0-30 s (longer while it keeps ending without a frame),
/// so the wrappers of a restarted daemon come back spread out.
#[derive(Debug)]
pub struct DefaultFeedPacing {
    pacer: ah_rest_client::herd::StreamPacer,
    rng: rand::rngs::StdRng,
}

impl Default for DefaultFeedPacing {
    fn default() -> Self {
        Self {
            pacer: ah_rest_client::herd::StreamPacer::new(),
            rng: <rand::rngs::StdRng as rand::SeedableRng>::from_entropy(),
        }
    }
}

impl FeedPacing for DefaultFeedPacing {
    fn overloaded(&mut self, retry_after: Option<Duration>) -> Duration {
        self.pacer.failed(
            ah_rest_client::herd::HubFailure::Failing,
            retry_after,
            &mut self.rng,
        )
    }
    fn dropped(&mut self) -> Duration {
        self.pacer.ended(&mut self.rng)
    }
    fn progressed(&mut self) {
        self.pacer.progressed();
    }
    fn no_relay(&mut self) -> Duration {
        NO_RELAY_RECHECK
    }
}

/// How one connection to the relay ended.
enum Ended {
    /// `429`/`503`, with its `Retry-After`.
    Overloaded(Option<Duration>),
    /// The stream ended, failed, or fell silent.
    Dropped(String),
    /// The daemon cannot serve this launch's hub.
    NoRelay(String),
    /// Nothing reads the feed any more.
    Closed,
}

/// Read one connection: `GET events` with the token, apply its frames to
/// `state` until it ends.
async fn read_relay(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    expected_hub: &str,
    state: &watch::Sender<FeedState>,
    pacing: &mut dyn FeedPacing,
) -> Ended {
    let url = format!("{base}{EVENTS_PATH}");
    let response = match http
        .get(&url)
        .header("Authorization", format!("AhUiToken {token}"))
        .header("Accept", "text/event-stream")
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return Ended::Dropped(format!("the daemon did not answer: {error}")),
    };
    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
    {
        // Delta-seconds or an HTTP-date, bounded (RA-M11's reading).
        let retry_after = ah_rest_client::herd::retry_after_header(response.headers());
        return Ended::Overloaded(retry_after);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Ended::NoRelay(format!("the daemon refused the wrapper's token ({status})"));
    }
    if !status.is_success() {
        return Ended::Dropped(format!("the daemon answered {status}"));
    }
    let mut body = response.bytes_stream();
    let mut parser = SseParser::default();
    let mut list: Option<AccountLimitsList> = None;
    let mut view: Option<AccountLimitsView> = None;
    loop {
        if state.is_closed() {
            return Ended::Closed;
        }
        let chunk = match tokio::time::timeout(SILENCE_TIMEOUT, body.next()).await {
            Err(_) => return Ended::Dropped("the daemon's stream fell silent".to_string()),
            Ok(None) => return Ended::Dropped("the daemon's stream ended".to_string()),
            Ok(Some(Err(error))) => {
                return Ended::Dropped(format!("the daemon's stream failed: {error}"));
            }
            Ok(Some(Ok(chunk))) => chunk,
        };
        let events = match parser.feed(&chunk) {
            Ok(events) => events,
            Err(reason) => return Ended::Dropped(reason),
        };
        for (event, data) in events {
            let frame = match decode(&event, &data) {
                Ok(frame) => frame,
                Err(error) => {
                    return Ended::Dropped(format!("an undecodable {event} event: {error}"));
                }
            };
            pacing.progressed();
            match frame {
                Frame::View(v) => {
                    if let Err(reason) = relays(Some(&v), expected_hub) {
                        return Ended::NoRelay(reason);
                    }
                    view = Some(v);
                }
                Frame::Snapshot(snapshot) => {
                    if let Err(reason) =
                        relays(snapshot.view.as_ref().or(view.as_ref()), expected_hub)
                    {
                        return Ended::NoRelay(reason);
                    }
                    state.send_replace(FeedState::Live(snapshot.clone()));
                    list = Some(snapshot);
                }
                Frame::Window(update) => {
                    let applied = match list.as_mut() {
                        Some(l) => apply_window_updated(l, &update).then_some(l),
                        None => None,
                    };
                    match applied {
                        Some(l) => {
                            state.send_replace(FeedState::Live(l.clone()));
                        }
                        // An account the list does not hold: a fresh snapshot.
                        None => {
                            return Ended::Dropped(
                                "an update for an account not in the list".to_string(),
                            );
                        }
                    }
                }
                Frame::Credentials(update) => {
                    let applied = match list.as_mut() {
                        Some(l) => apply_credentials_updated(l, &update).then_some(l),
                        None => None,
                    };
                    match applied {
                        Some(l) => {
                            state.send_replace(FeedState::Live(l.clone()));
                        }
                        None => {
                            return Ended::Dropped(
                                "an update for an account not in the list".to_string(),
                            );
                        }
                    }
                }
                Frame::Other => {}
            }
        }
    }
}

/// Run the feed until every [`watch::Receiver`] of `state` is gone.
/// `expected_hub` is [`relay_hub_for_launch`]'s answer; `None` means no relay
/// can serve this launch, and the feed only says so.
pub async fn run_feed<C, F>(
    expected_hub: Option<String>,
    connect: C,
    state: watch::Sender<FeedState>,
    mut pacing: Box<dyn FeedPacing>,
) where
    C: Fn() -> F,
    F: std::future::Future<Output = Result<DaemonEndpoint, ConnectError>>,
{
    let Some(expected_hub) = expected_hub else {
        state.send_replace(FeedState::NoRelay(
            "the daemon's account-limits hub is not this launch's hub".to_string(),
        ));
        return;
    };
    let http = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
    {
        Ok(http) => http,
        Err(error) => {
            state.send_replace(FeedState::NoRelay(format!("no HTTP client: {error}")));
            return;
        }
    };
    loop {
        let wait = match connect().await {
            Err(ConnectError::NoDaemon(reason)) | Err(ConnectError::Refused(reason)) => {
                tracing::debug!(%reason, "account limits: no daemon relay; the popup reads the hub");
                state.send_replace(FeedState::NoRelay(reason));
                pacing.no_relay()
            }
            // The endpoint (and the control connection its token is bound
            // to) is held, owned, for the connection's life; the reader
            // borrows only its strings, so the feed's future stays `Send`.
            Ok(endpoint) => match read_relay(
                &http,
                &endpoint.base,
                endpoint.token.as_str(),
                &expected_hub,
                &state,
                pacing.as_mut(),
            )
            .await
            {
                Ended::Closed => return,
                Ended::NoRelay(reason) => {
                    tracing::info!(%reason, "account limits: the daemon cannot relay this launch's hub; the popup reads the hub");
                    state.send_replace(FeedState::NoRelay(reason));
                    pacing.no_relay()
                }
                Ended::Overloaded(retry_after) => {
                    keep_last(&state);
                    pacing.overloaded(retry_after)
                }
                Ended::Dropped(reason) => {
                    tracing::debug!(%reason, "account limits: the daemon's stream dropped; reconnecting");
                    keep_last(&state);
                    pacing.dropped()
                }
            },
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = state.closed() => return,
        }
    }
}

/// Between connections the last list stands (`Retrying`), never `NoRelay`.
fn keep_last(state: &watch::Sender<FeedState>) {
    state.send_modify(|current| {
        let last = match std::mem::replace(current, FeedState::Starting) {
            FeedState::Live(list) => Some(list),
            FeedState::Retrying(last) => last,
            _ => None,
        };
        *current = FeedState::Retrying(last);
    });
}

/// A minimal `text/event-stream` parser (https://html.spec.whatwg.org/multipage/server-sent-events.html):
/// `event:` and `data:` lines (several `data:` lines join with `\n`), a blank
/// line ends an event, `:` lines are comments (the keep-alives).
#[derive(Default)]
struct SseParser {
    buffer: Vec<u8>,
    event: String,
    data: Vec<String>,
    size: usize,
}

impl SseParser {
    fn feed(&mut self, chunk: &[u8]) -> Result<Vec<(String, String)>, String> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    let event = if self.event.is_empty() {
                        "message".to_string()
                    } else {
                        std::mem::take(&mut self.event)
                    };
                    out.push((event, self.data.join("\n")));
                }
                self.event.clear();
                self.data.clear();
                self.size = 0;
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = line
                .split_once(':')
                .map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
            match field {
                "event" => self.event = value.to_string(),
                "data" => {
                    self.size += value.len();
                    if self.size > MAX_EVENT_BYTES {
                        return Err("an event larger than the feed reads".to_string());
                    }
                    self.data.push(value.to_string());
                }
                _ => {}
            }
        }
        if self.buffer.len() > MAX_EVENT_BYTES {
            return Err("a line larger than the feed reads".to_string());
        }
        Ok(out)
    }
}

/// [`AccountSource`] reading the daemon's relay while it serves this
/// launch's hub, and the hub itself (`fallback`) otherwise.
pub struct DaemonAccountSource {
    state: watch::Receiver<FeedState>,
    fallback: Arc<RestAccountSource>,
    /// The feed task, aborted with the last clone of the source.
    _task: Arc<AbortOnDrop>,
}

struct AbortOnDrop(Mutex<Option<tokio::task::JoinHandle<()>>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Ok(mut task) = self.0.lock() {
            if let Some(task) = task.take() {
                task.abort();
            }
        }
    }
}

impl DaemonAccountSource {
    /// A source over the feed [`run_feed`] runs (spawned here), with
    /// `fallback` for when the daemon cannot serve this launch's hub.
    pub fn spawn<C, F>(
        expected_hub: Option<String>,
        connect: C,
        pacing: Box<dyn FeedPacing>,
        fallback: Arc<RestAccountSource>,
    ) -> Arc<Self>
    where
        C: Fn() -> F + Send + 'static,
        F: std::future::Future<Output = Result<DaemonEndpoint, ConnectError>> + Send + 'static,
    {
        let (tx, rx) = watch::channel(FeedState::Starting);
        let task = tokio::spawn(run_feed(expected_hub, connect, tx, pacing));
        Arc::new(Self {
            state: rx,
            fallback,
            _task: Arc::new(AbortOnDrop(Mutex::new(Some(task)))),
        })
    }

    /// What the feed knows now.
    pub fn state(&self) -> FeedState {
        self.state.borrow().clone()
    }

    /// Changes of the feed, for a model that waits on them (RA-M4's wake).
    pub fn changes(&self) -> watch::Receiver<FeedState> {
        self.state.clone()
    }
}

impl AccountSource for DaemonAccountSource {
    fn limits(&self) -> BoxFuture<'static, Result<AccountLimitsList, AccountSourceError>> {
        match self.state() {
            FeedState::Live(list) | FeedState::Retrying(Some(list)) => {
                Box::pin(async move { Ok(list) })
            }
            // Starting, or retrying an overloaded daemon with nothing yet:
            // never the hub (the herd), no answer yet.
            FeedState::Starting | FeedState::Retrying(None) => {
                Box::pin(async { Err(AccountSourceError::NoAnswer) })
            }
            FeedState::NoRelay(_) => self.fallback.limits(),
        }
    }

    fn alternates(
        &self,
        agent: &str,
    ) -> BoxFuture<'static, Result<AccountPickerItems, AccountSourceError>> {
        self.fallback.alternates(agent)
    }

    /// The hub's plan-worth listing, from the hub, as the alternates: the
    /// relay carries only the limits.
    fn plan_worth(&self) -> BoxFuture<'static, Result<PlanWorthList, AccountSourceError>> {
        self.fallback.plan_worth()
    }

    fn switch(
        &self,
        request: AccountSwitchRequest,
    ) -> BoxFuture<'static, Result<AccountSwitchResponse, AccountSwitchClientError>> {
        self.fallback.switch(request)
    }

    /// The feed's state now, then each change, as the model reads it: fed
    /// (no poll) while the relay serves or is being retried, polled only
    /// without a relay. The stream ends when the feed does.
    fn live(&self) -> Option<futures_util::stream::BoxStream<'static, SourceState>> {
        let changes = self.state.clone();
        Some(Box::pin(futures_util::stream::unfold(
            (changes, true),
            |(mut changes, first)| async move {
                if !first && changes.changed().await.is_err() {
                    return None;
                }
                let state = source_state(&changes.borrow_and_update());
                Some((state, (changes, false)))
            },
        )))
    }

    /// The hub fallback's pace (RA-M3): every 5 minutes, where a wrapper
    /// polled every 30 s.
    fn poll_interval(&self) -> Option<Duration> {
        Some(FALLBACK_POLL_INTERVAL)
    }

    /// The hub fallback's FIRST read: within [`FALLBACK_FIRST_READ_SPREAD`]
    /// of the launch (or of the relay going away), not anywhere in the 5
    /// minutes, so the runway and the account show at once (issues/2026-12-03-
    /// a-launch-without-a-daemon-relay-shows-no-runway-for-up-to-five-minutes.org).
    /// One read, then the 5-minute cadence: no read is added.
    fn first_poll_spread(&self) -> Option<Duration> {
        Some(FALLBACK_FIRST_READ_SPREAD)
    }
}

/// How long after a launch the hub fallback makes its one first read: drawn
/// over this, as a stream's first connection is
/// ([`ah_rest_client::herd::FIRST_CONNECT_SPREAD`]), so wrappers launched
/// together still spread.
pub const FALLBACK_FIRST_READ_SPREAD: Duration = ah_rest_client::herd::FIRST_CONNECT_SPREAD;

/// The interval of the hub fallback's poll ([`DaemonAccountSource`]).
pub const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The model's reading of the feed's state: an overloaded or reconnecting
/// relay is still the source (the ruling of 2026-11-27: never the hub).
fn source_state(state: &FeedState) -> SourceState {
    match state {
        FeedState::Live(list) => SourceState::Pushed(Some(Arc::new(list.clone()))),
        FeedState::Retrying(last) => SourceState::Pushed(last.clone().map(Arc::new)),
        FeedState::Starting => SourceState::Pushed(None),
        FeedState::NoRelay(_) => SourceState::Poll,
    }
}

#[cfg(test)]
mod tests {
    //! The daemon and the hub are fakes on loopback (axum): the daemon's
    //! relay route serves SSE frames in the shape the relay sends them, and
    //! the hub's `GET /api/v1/account-limits` counts its callers. What is
    //! under test is the feed's choice between them, which a real daemon
    //! and hub would only make slower and less controllable; the real relay
    //! is covered by `ah-rest-server`'s `account_limits_hub_relay` and RA-M3's
    //! `fifty_wrappers_make_one_hub_connection`.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Response, StatusCode};
    use axum::routing::get;
    use serde_json::{Value, json};

    const NOW_MS: i64 = 1_800_000_000_000;

    fn window(kind: &str, used: f64) -> Value {
        json!({
            "window_kind": kind, "scope": "", "label": null, "used_percent": used,
            "used": null, "limit_value": null, "unit": null, "status": "ok",
            "reset_at_ms": NOW_MS + 3_600_000, "window_seconds": null,
            "observed_at_ms": NOW_MS, "freshness": "fresh", "source": "proxy_header",
            "source_detail": null, "device_id": "laptop",
        })
    }

    fn account(name: &str, windows: Vec<Value>) -> Value {
        json!({
            "account_id": format!("claude:{name}"), "agent": "claude", "name": name,
            "limit_provider": "anthropic", "plan_tier": "max_20x", "signed_in": "signed_in",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "windows": windows, "credentials": [], "collectors": [], "no_limit_source": false,
        })
    }

    fn list(origin: &str, hub: Option<&str>, used: f64) -> Value {
        let mut view = json!({ "origin": origin });
        if let Some(hub) = hub {
            view["hub"] = json!(hub);
        }
        json!({ "now_ms": NOW_MS, "accounts": [account("work", vec![window("rolling_5h", used)])], "view": view })
    }

    fn parse_list(value: Value) -> AccountLimitsList {
        serde_json::from_value(value).expect("an account-limits list")
    }

    #[test]
    fn frames_apply_as_the_webui_applies_them() {
        let mut l = parse_list(list("hub", Some("home"), 10.0));
        let update: AccountLimitWindowUpdated = serde_json::from_value(json!({
            "account_id": "claude:work",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "window": window("rolling_5h", 55.0), "now_ms": NOW_MS + 1,
        }))
        .unwrap();
        assert!(apply_window_updated(&mut l, &update));
        assert_eq!(
            l.accounts[0].windows.len(),
            1,
            "the same window is replaced"
        );
        assert_eq!(l.accounts[0].windows[0].used_percent, Some(55.0));
        let weekly: AccountLimitWindowUpdated = serde_json::from_value(json!({
            "account_id": "claude:work",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "window": window("weekly", 5.0), "now_ms": NOW_MS + 2,
        }))
        .unwrap();
        assert!(apply_window_updated(&mut l, &weekly));
        assert_eq!(l.accounts[0].windows.len(), 2, "a new window is added");
        let stranger: AccountLimitWindowUpdated = serde_json::from_value(json!({
            "account_id": "claude:other",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "window": window("weekly", 5.0), "now_ms": NOW_MS + 3,
        }))
        .unwrap();
        assert!(
            !apply_window_updated(&mut l, &stranger),
            "an unknown account asks for a snapshot"
        );
        let credentials: AccountCredentialsUpdated = serde_json::from_value(json!({
            "account_id": "claude:work", "signed_in": "signed_out", "plan_tier": null,
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "credentials": [], "now_ms": NOW_MS + 4,
        }))
        .unwrap();
        assert!(apply_credentials_updated(&mut l, &credentials));
        assert_eq!(l.accounts[0].signed_in, "signed_out");
        assert_eq!(l.now_ms, NOW_MS + 4);
    }

    #[test]
    fn the_parser_joins_data_lines_and_skips_comments() {
        let mut p = SseParser::default();
        let events = p
            .feed(b": keep-alive\n\nevent: snapshot\ndata: {\"a\":\ndata: 1}\n\nevent: x\n")
            .unwrap();
        assert_eq!(
            events,
            vec![("snapshot".to_string(), "{\"a\":\n1}".to_string())]
        );
        assert_eq!(
            p.feed(b"data: 2\r\n\r\n").unwrap(),
            vec![("x".to_string(), "2".to_string())]
        );
    }

    /// What the fake daemon's relay route does.
    #[derive(Clone, Copy)]
    enum Daemon {
        /// A snapshot of `home`, then a `window_updated`, then keep-alives.
        Live,
        /// `429` with `Retry-After: 1` for the first two requests, then `Live`.
        OverloadedFirst,
        /// A snapshot of another hub.
        OtherHub,
        /// A snapshot with no hub (`local_only`).
        LocalOnly,
    }

    struct Fakes {
        daemon: Daemon,
        daemon_requests: AtomicUsize,
        hub_requests: AtomicUsize,
    }

    async fn events(State(fakes): State<Arc<Fakes>>) -> Response<Body> {
        let n = fakes.daemon_requests.fetch_add(1, Ordering::SeqCst);
        let snapshot = match fakes.daemon {
            Daemon::OverloadedFirst if n < 2 => {
                return Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .header("Retry-After", "1")
                    .body(Body::empty())
                    .unwrap();
            }
            Daemon::Live | Daemon::OverloadedFirst => list("hub", Some("home"), 10.0),
            Daemon::OtherHub => list("hub", Some("elsewhere"), 10.0),
            Daemon::LocalOnly => list("local_only", None, 10.0),
        };
        let update = json!({
            "account_id": "claude:work",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "window": window("rolling_5h", 70.0), "now_ms": NOW_MS + 5,
        });
        let frames = vec![
            format!("event: snapshot\ndata: {snapshot}\n\n"),
            format!("event: window_updated\ndata: {update}\n\n"),
        ];
        let stream = futures_util::stream::iter(frames.into_iter().map(Ok::<_, std::io::Error>))
            .chain(futures_util::stream::unfold((), |()| async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Some((Ok(": keep-alive\n\n".to_string()), ()))
            }));
        Response::builder()
            .header("Content-Type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap()
    }

    async fn hub_limits(State(fakes): State<Arc<Fakes>>) -> axum::Json<Value> {
        fakes.hub_requests.fetch_add(1, Ordering::SeqCst);
        axum::Json(list("hub", Some("home"), 99.0))
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{addr}/")
    }

    /// Short waits, `Retry-After` honoured (capped so the test stays short).
    struct QuickPacing;
    impl FeedPacing for QuickPacing {
        fn overloaded(&mut self, retry_after: Option<Duration>) -> Duration {
            retry_after.unwrap_or(Duration::from_millis(50)).min(Duration::from_millis(300))
        }
        fn dropped(&mut self) -> Duration {
            Duration::from_millis(50)
        }
        fn progressed(&mut self) {}
        fn no_relay(&mut self) -> Duration {
            Duration::from_secs(600)
        }
    }

    /// A source over the fakes, its daemon present (`daemon_up`) or not.
    async fn source(
        daemon: Daemon,
        daemon_up: bool,
        expected: Option<&str>,
    ) -> (Arc<DaemonAccountSource>, Arc<Fakes>) {
        let fakes = Arc::new(Fakes {
            daemon,
            daemon_requests: AtomicUsize::new(0),
            hub_requests: AtomicUsize::new(0),
        });
        let daemon_base = serve(
            Router::new()
                .route("/api/v1/account-limits/events", get(events))
                .with_state(fakes.clone()),
        )
        .await;
        let hub_base = serve(
            Router::new()
                .route("/api/v1/account-limits", get(hub_limits))
                .with_state(fakes.clone()),
        )
        .await;
        let hub = RestAccountSource::new(
            ah_rest_client::RestClient::from_url(
                hub_base.trim_end_matches('/'),
                ah_rest_client::AuthConfig::default(),
            )
            .expect("client"),
            "session-1",
        );
        let connect = move || {
            let base = daemon_base.clone();
            async move {
                if daemon_up {
                    Ok(DaemonEndpoint {
                        base,
                        token: zeroize::Zeroizing::new("token".to_string()),
                        control: None,
                    })
                } else {
                    Err(ConnectError::NoDaemon("no control socket".to_string()))
                }
            }
        };
        let source = DaemonAccountSource::spawn(
            expected.map(str::to_string),
            connect,
            Box::new(QuickPacing),
            hub,
        );
        (source, fakes)
    }

    async fn settle(source: &DaemonAccountSource, until: impl Fn(&FeedState) -> bool) -> FeedState {
        let mut changes = source.changes();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if until(&changes.borrow()) {
                    return changes.borrow().clone();
                }
                changes.changed().await.expect("the feed runs");
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the feed did not settle: {:?}", source.state()))
    }

    fn used(list: &AccountLimitsList) -> Option<f64> {
        list.accounts[0].windows[0].used_percent
    }

    #[tokio::test]
    async fn the_popup_reads_the_daemons_relay_and_never_the_hub() {
        let (source, fakes) = source(Daemon::Live, true, Some("home")).await;
        settle(
            &source,
            |s| matches!(s, FeedState::Live(l) if used(l) == Some(70.0)),
        )
        .await;
        let answer = source.limits().await.expect("an answer from the relay");
        assert_eq!(
            used(&answer),
            Some(70.0),
            "the snapshot, then the window_updated applied"
        );
        assert_eq!(
            fakes.hub_requests.load(Ordering::SeqCst),
            0,
            "the hub was never asked"
        );
        assert_eq!(
            fakes.daemon_requests.load(Ordering::SeqCst),
            1,
            "one stream, held"
        );
    }

    /// The ruling of 2026-11-27: an overloaded daemon is asked again, never
    /// traded for the hub (that moves the herd onto the hub).
    #[tokio::test]
    async fn an_overloaded_daemon_is_retried_and_the_hub_is_not_asked() {
        let (source, fakes) = source(Daemon::OverloadedFirst, true, Some("home")).await;
        settle(&source, |s| matches!(s, FeedState::Retrying(None))).await;
        assert!(
            matches!(source.limits().await, Err(AccountSourceError::NoAnswer)),
            "while the daemon is overloaded the popup has no answer, not the hub's"
        );
        settle(&source, |s| matches!(s, FeedState::Live(_))).await;
        assert!(
            fakes.daemon_requests.load(Ordering::SeqCst) >= 3,
            "the daemon was asked again"
        );
        assert_eq!(
            fakes.hub_requests.load(Ordering::SeqCst),
            0,
            "the hub was never asked"
        );
    }

    #[tokio::test]
    async fn without_a_daemon_the_popup_reads_the_hub() {
        let (source, fakes) = source(Daemon::Live, false, Some("home")).await;
        settle(&source, |s| matches!(s, FeedState::NoRelay(_))).await;
        let answer = source.limits().await.expect("the hub's answer");
        assert_eq!(used(&answer), Some(99.0));
        assert_eq!(fakes.hub_requests.load(Ordering::SeqCst), 1);
    }

    /// issues/2026-12-03-a-launch-without-a-daemon-relay-shows-no-runway-for-
    /// up-to-five-minutes.org: the hub fallback keeps its 5-minute cadence
    /// and names a 3 s spread for its one first read, which the account
    /// model draws the launch's read over (`account_popup`'s
    /// `a_launch_on_the_hub_fallback_reads_once_at_launch_then_keeps_the_cadence`).
    #[tokio::test]
    async fn the_hub_fallback_reads_first_within_three_seconds_then_every_five_minutes() {
        let (source, _fakes) = source(Daemon::Live, false, Some("home")).await;
        settle(&source, |s| matches!(s, FeedState::NoRelay(_))).await;
        assert_eq!(source.poll_interval(), Some(Duration::from_secs(5 * 60)));
        assert_eq!(source.first_poll_spread(), Some(Duration::from_secs(3)));
    }

    #[tokio::test]
    async fn a_relay_of_another_hub_or_of_none_is_not_used() {
        for daemon in [Daemon::OtherHub, Daemon::LocalOnly] {
            let (source, fakes) = source(daemon, true, Some("home")).await;
            settle(&source, |s| matches!(s, FeedState::NoRelay(_))).await;
            assert_eq!(
                used(&source.limits().await.expect("the hub's answer")),
                Some(99.0)
            );
            assert_eq!(fakes.hub_requests.load(Ordering::SeqCst), 1);
        }
        // The configuration already says the relay is another hub's: the
        // daemon is not even asked.
        let (source, fakes) = source(Daemon::Live, true, None).await;
        settle(&source, |s| matches!(s, FeedState::NoRelay(_))).await;
        assert_eq!(fakes.daemon_requests.load(Ordering::SeqCst), 0);
    }
}
