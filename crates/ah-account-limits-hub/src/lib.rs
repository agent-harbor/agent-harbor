// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits **hub-view reader** (`specs/Account-Limits-Dashboard.md`
//! § "Hub as the source of truth", "Pull: every display surface from the
//! hub", "The local fallback copy" and "Failure modes"; milestone AL40 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every display surface reads the fleet-wide view **from the hub**, the
//! Agent Harbor server the device's `credentials.account-limits.sync-server`
//! names. [`HubViewReader`] implements that pull once, for the device
//! daemon's relay (`ah-rest-server`), the CLI and the TUI:
//!
//! * [`HubViewReader::list`], [`HubViewReader::account`],
//!   [`HubViewReader::history`] and [`HubViewReader::events`] read the hub's
//!   routes through a [`HubTransport`] that carries the caller's own catalog
//!   credential, each request bounded by `hub-timeout` and every answer by
//!   [`ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES`];
//! * on a failure they read the device's local copy instead (a
//!   [`LocalCopy`]) and mark the answer `local_fallback` with a reason from a
//!   fixed vocabulary;
//! * every answer carries the [`AccountLimitsView`]: answers are
//!   [`Viewed`] values, which can only be built with a view, so no answer
//!   leaves the reader unmarked.
//!
//! **Outages.** A reader keeps one outage state per hub. After a failure it
//! serves the fallback at once, without waiting for the hub again, and
//! re-probes the hub in the background (1 s, doubling to 30 s, as AL16's
//! sync worker backs off). The probe asks a cheap route that the same
//! credential and grant must pass ([`PROBE_PATH`]), never the list: an
//! outage is often a slow hub, and a full list read per probe added to the
//! very queue that made it slow (OBS-M16's hub volume review, 2026-12-01).
//! When the hub answers, the outage ends and every
//! open stream of the reader reconnects and sends a `view` and a fresh
//! `snapshot` from the hub. So only the first read after a failure waits for
//! the timeout.
//!
//! **Several addresses** (milestone AL49; `addresses`). A hub's catalog
//! entry may name it by `url` and `fallback_urls`. Each request's
//! `hub-timeout` is the deadline the transport's address resolver walks the
//! addresses under; the resolver alone chooses the address, and a fallback
//! that answers is the hub's answer (`view.origin` `hub`, no banner). The
//! reader's outage starts only when the walk as a whole fails: every
//! address refused (`all_addresses_unreachable`), the deadline ran out
//! (`all_addresses_timeout`), or an address answered with a failure (a
//! `401`, a `5xx`: the reasons of AL40, never retried at another address).
//! The outage's background probe is one more walk, so the resolver's
//! stickiness and its re-probe of `url` go on underneath the reader's
//! backoff, never beside it.
//!
//! **Scope.** While the local copy's last merge with the hub is younger than
//! `fallback-max-age`, the fallback is the merged fleet copy
//! (`scope: fleet`); when it is older, or the copy never merged, it is this
//! device's own rows only (`scope: own_device`), which the [`LocalCopy`]
//! renders.
//!
//! **What the reader never does.** It takes no target from its caller's
//! request: the hub is what the [`HubResolver`] names. It forwards no caller
//! credential: the transport carries the resolver's. It passes no byte of the
//! hub's answer through: answers are decoded into the contract types and
//! re-encoded by the caller, so a field the contract does not have is
//! dropped, and the hub's own `sync_status` (the hub's synchronization, not
//! this device's) is cleared.
//!
//! **The dense table's rules.** [`dense`] holds what the terminal surfaces
//! that read this reader's view must agree on (the WebUI's dense-table order,
//! the bar's reading of the ideal-burn marker, the ETA's words, the reset,
//! bankable-reset and freshness cells): `ah account-limits` and the `ah tui`
//! limits page (milestones AL42, AL43) both lay them out.

pub mod addresses;
pub mod dense;
mod stream;
pub mod transport;

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ah_rest_api_contract::{
    ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES, ACCOUNT_LIMITS_NO_SUCH_ACCOUNT, AccountLimitHistory,
    AccountLimitHistoryQuery, AccountLimits, AccountLimitsList, AccountLimitsQuery,
    AccountLimitsView, view_origin, view_reason, view_scope,
};
use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::de::DeserializeOwned;
use tokio::sync::watch;

pub use addresses::{Attempt, HubAddresses, SelectorClock, WalkError};
pub use stream::StreamFrame;
pub use transport::{HubAnswer, HubEventStream, HubTransport, RestHubTransport, TransportError};

/// The first wait before the hub is probed again after a failure.
pub const INITIAL_PROBE_BACKOFF: Duration = Duration::from_secs(1);

/// The route the outage probe asks: the AL16 pull of the latest windows
/// changed after the end of time, which authenticates and authorizes like
/// the list (the same data credential, the `account-limits` grant) and is
/// answered by one store query that matches no row. A hub that does not
/// serve it (`404`, one that predates AL16) is probed with the list
/// instead.
pub const PROBE_PATH: &str = "api/v1/account-limits/sync/windows?changed_since=9223372036854775807";

/// The largest probe answer the reader accepts: an empty pull is a few
/// dozen bytes.
const PROBE_ANSWER_MAX_BYTES: usize = 64 * 1024;

/// The longest wait between two probes of an unreachable hub.
pub const MAX_PROBE_BACKOFF: Duration = Duration::from_secs(30);

/// How long the hub's stream may be silent before it counts as a timeout:
/// three of its 15 s keep-alives.
pub const STREAM_SILENCE_TIMEOUT: Duration = Duration::from_secs(45);

// ---------------------------------------------------------------------------
// Which hub
// ---------------------------------------------------------------------------

/// The hub a reader reads, with the credential its transport carries.
#[derive(Clone)]
pub struct HubTarget {
    /// The hub's `[servers.<name>]` catalog name, which `view.hub` carries.
    /// Never its URL.
    pub name: String,
    /// What identifies this hub for the outage state: a new identity (another
    /// catalog name, or the entry's URL changed) starts with no outage. It
    /// may hold the URL and is never shown.
    pub identity: String,
    /// The connection, with the caller's own credential for the hub.
    pub transport: Arc<dyn HubTransport>,
}

impl std::fmt::Debug for HubTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubTarget").field("name", &self.name).finish_non_exhaustive()
    }
}

/// What the configuration says about the hub.
#[derive(Clone, Debug)]
pub enum HubChoice {
    /// No `sync-server`: the device has no fleet view (`local_only`).
    NotConfigured,
    /// The configuration names a hub that cannot be read: the name is not in
    /// the catalog, or no client could be made for it. Every read serves the
    /// fallback, `refused`.
    Unusable {
        /// The catalog name the configuration gives.
        name: String,
    },
    /// The hub, ready to be read.
    Hub(HubTarget),
}

impl HubChoice {
    /// The catalog name, when one is configured.
    pub fn name(&self) -> Option<&str> {
        match self {
            HubChoice::NotConfigured => None,
            HubChoice::Unusable { name } => Some(name),
            HubChoice::Hub(target) => Some(&target.name),
        }
    }
}

/// `credentials.account-limits.hub-timeout` and `fallback-max-age`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderSettings {
    /// How long a read waits for the hub (default 3 s).
    pub hub_timeout: Duration,
    /// The oldest fleet copy the fallback shows (default 24 h).
    pub fallback_max_age: Duration,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self {
            hub_timeout: Duration::from_secs(3),
            fallback_max_age: Duration::from_secs(24 * 60 * 60),
        }
    }
}

/// The resolver's answer: the hub and the settings, read now.
#[derive(Clone, Debug)]
pub struct HubResolution {
    /// The hub.
    pub choice: HubChoice,
    /// The settings.
    pub settings: ReaderSettings,
}

/// Resolves the hub and the settings from the current configuration. Called
/// on every read, so a configuration change takes effect without a restart;
/// a caller that resolves a credential caches its client itself.
pub type HubResolver = Arc<dyn Fn() -> HubResolution + Send + Sync>;

/// The clock `as_of_ms`, `hub_unreachable_since_ms` and the staleness bound
/// are read on (Unix milliseconds): the local copy's own.
pub type ReaderClock = Arc<dyn Fn() -> i64 + Send + Sync>;

// ---------------------------------------------------------------------------
// The local copy
// ---------------------------------------------------------------------------

/// Which rows of the local copy an answer holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyScope {
    /// Every row: this device's and those the last pull brought.
    Fleet,
    /// Only rows this device observed (windows, credential facts, collector
    /// state and refreshes whose device is this one).
    OwnDevice,
}

impl CopyScope {
    fn as_str(self) -> &'static str {
        match self {
            CopyScope::Fleet => view_scope::FLEET,
            CopyScope::OwnDevice => view_scope::OWN_DEVICE,
        }
    }
}

/// Why the local copy did not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalError {
    /// The copy does not list the account.
    NotFound,
    /// The request is malformed; the message is the copy's own fixed text.
    BadRequest(String),
    /// The copy cannot be read.
    Unavailable,
}

/// The device's local copy of the fleet view: its own rows merged with the
/// rows the AL16 pull last brought from the hub. The daemon's store in the
/// daemon (`ah-rest-server`'s relay); the daemon's routes with `?view=local`,
/// else the daemon database read-only, in the CLI and the TUI.
///
/// Its answers carry no `view`: the reader sets it.
#[async_trait]
pub trait LocalCopy: Send + Sync {
    /// The list for `query`, holding the rows of `scope`.
    async fn list(
        &self,
        query: &AccountLimitsQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitsList, LocalError>;

    /// One account, holding the rows of `scope`.
    async fn account(
        &self,
        account_id: &str,
        scope: CopyScope,
    ) -> Result<AccountLimits, LocalError>;

    /// One window's history, holding the rows of `scope`.
    async fn history(
        &self,
        account_id: &str,
        query: &AccountLimitHistoryQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitHistory, LocalError>;

    /// When the copy last merged the hub's rows (the sync's last successful
    /// exchange), on the [`ReaderClock`]; `None` when it never has.
    async fn last_merged_at_ms(&self) -> Option<i64>;

    /// A notification of every write to the copy, for a stream serving it:
    /// the stream re-reads the copy after a burst of them. `None`
    /// when the copy has none (the stream then serves one snapshot).
    fn changes(&self) -> Option<BoxStream<'static, ()>>;
}

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

mod sealed {
    pub trait Sealed {}
    impl Sealed for ah_rest_api_contract::AccountLimitsList {}
    impl Sealed for ah_rest_api_contract::AccountLimits {}
    impl Sealed for ah_rest_api_contract::AccountLimitHistory {}
}

/// An answer type that carries a `view`: the list, one account, a history.
pub trait CarriesView: sealed::Sealed + Clone + std::fmt::Debug + Send + 'static {
    /// The answer's `view` field.
    fn view_slot(&mut self) -> &mut Option<AccountLimitsView>;
    /// The answer's time (`now_ms`), which the answer of a hub that predates
    /// the `view` object is read as of; `None` when the answer has none.
    fn answer_now_ms(&self) -> Option<i64>;
    /// Drop what the hub serves about itself rather than the fleet: the
    /// list's `sync_status` is the hub's own synchronization.
    fn clear_hub_local_fields(&mut self) {}
}

impl CarriesView for AccountLimitsList {
    fn view_slot(&mut self) -> &mut Option<AccountLimitsView> {
        &mut self.view
    }
    fn answer_now_ms(&self) -> Option<i64> {
        Some(self.now_ms)
    }
    fn clear_hub_local_fields(&mut self) {
        self.sync_status = None;
        // A list's accounts never carry their own view.
        for account in &mut self.accounts {
            account.view = None;
        }
    }
}

impl CarriesView for AccountLimits {
    fn view_slot(&mut self) -> &mut Option<AccountLimitsView> {
        &mut self.view
    }
    fn answer_now_ms(&self) -> Option<i64> {
        // A one-account answer has no `now_ms`.
        None
    }
}

impl CarriesView for AccountLimitHistory {
    fn view_slot(&mut self) -> &mut Option<AccountLimitsView> {
        &mut self.view
    }
    fn answer_now_ms(&self) -> Option<i64> {
        Some(self.now_ms)
    }
}

/// An answer with its view. The only constructor sets the view, both here
/// and in the answer's own `view` field, so an answer of the reader can
/// never be unmarked (spec § "The local fallback copy", "Never presented as
/// the hub's view").
#[derive(Clone, Debug)]
pub struct Viewed<T: CarriesView> {
    value: T,
    view: AccountLimitsView,
}

impl<T: CarriesView> Viewed<T> {
    fn new(mut value: T, view: AccountLimitsView) -> Self {
        *value.view_slot() = Some(view.clone());
        Self { value, view }
    }

    /// Where the answer comes from.
    pub fn view(&self) -> &AccountLimitsView {
        &self.view
    }

    /// The answer, its `view` set.
    pub fn value(&self) -> &T {
        &self.value
    }

    /// The answer, its `view` set.
    pub fn into_inner(self) -> T {
        self.value
    }

    /// Change the answer's content without touching its view (a caller that
    /// adds its own fields, such as the daemon's `sync_status`).
    pub fn map_value(mut self, edit: impl FnOnce(&mut T)) -> Self {
        edit(&mut self.value);
        *self.value.view_slot() = Some(self.view.clone());
        self
    }
}

/// How a read is served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ReadMode {
    /// The hub, falling back to the local copy (marked).
    #[default]
    Hub,
    /// The local copy, marked `local` (`?view=local`, `--local`).
    Local,
}

/// Why a read has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The account does not exist in the view read (the hub's own `404` is
    /// passed on, never replaced by the local copy).
    NotFound,
    /// The request is malformed (a fixed message).
    BadRequest(String),
    /// Neither the hub nor the local copy could answer.
    Unavailable,
}

/// Why the hub produced no answer, in the `view.reason` vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubFailure {
    /// No connection.
    Unreachable,
    /// No answer within `hub-timeout`, or a stream silent for 45 s.
    Timeout,
    /// The credential was refused, or the configured hub cannot be used.
    Refused,
    /// A `5xx`, or an answer above the size bound.
    Unavailable,
    /// The routes are not served there (`404` on the list, `503`, or an
    /// answer that is not the contract).
    Unsupported,
    /// Milestone AL49: every address of a multi-address entry refused (the
    /// resolver's `AllAddressesRefused`).
    AllAddressesRefused,
    /// Milestone AL49: `hub-timeout` ran out before any address of a
    /// multi-address entry answered (the resolver's `DeadlineExhausted`).
    DeadlineExhausted,
}

impl HubFailure {
    /// The `view.reason` spelling.
    pub fn reason(self) -> &'static str {
        match self {
            HubFailure::Unreachable => view_reason::UNREACHABLE,
            HubFailure::Timeout => view_reason::TIMEOUT,
            HubFailure::Refused => view_reason::REFUSED,
            HubFailure::Unavailable => view_reason::UNAVAILABLE,
            HubFailure::Unsupported => view_reason::UNSUPPORTED,
            HubFailure::AllAddressesRefused => view_reason::ALL_ADDRESSES_UNREACHABLE,
            HubFailure::DeadlineExhausted => view_reason::ALL_ADDRESSES_TIMEOUT,
        }
    }

    /// The failure of a transport error.
    fn of_transport(error: TransportError) -> Self {
        match error {
            TransportError::Unreachable => HubFailure::Unreachable,
            TransportError::Timeout => HubFailure::Timeout,
            TransportError::Refused => HubFailure::Refused,
            TransportError::TooLarge => HubFailure::Unavailable,
            TransportError::Status(status) => Self::of_status(status),
            TransportError::AllAddressesRefused => HubFailure::AllAddressesRefused,
            TransportError::DeadlineExhausted => HubFailure::DeadlineExhausted,
        }
    }

    /// The failure of a status that is not an answer.
    fn of_status(status: u16) -> Self {
        match status {
            401 | 403 => HubFailure::Refused,
            404 | 503 => HubFailure::Unsupported,
            500..=599 => HubFailure::Unavailable,
            _ => HubFailure::Unsupported,
        }
    }
}

/// What the hub said to one read.
enum HubOutcome<T> {
    Answer(T),
    NotFound,
    BadRequest,
    Failed(HubFailure),
}

/// The problem document's `detail`, if the body is one.
fn problem_detail(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("detail")?
        .as_str()
        .map(str::to_string)
}

/// One read route of the hub.
#[async_trait]
trait Route: Send + Sync {
    type Answer: CarriesView + DeserializeOwned;
    /// The path and query, relative to the hub's base URL.
    fn path(&self) -> String;
    /// The account the route names, if it names one.
    fn account_id(&self) -> Option<&str> {
        None
    }
    /// Whether the hub's `404` with [`ACCOUNT_LIMITS_NO_SUCH_ACCOUNT`] is the
    /// answer (one account), rather than a hub that lacks the routes.
    const ACCOUNT_SCOPED: bool;
    /// Whether the hub's `400` is passed on (the history's range checks).
    const PASSES_BAD_REQUEST: bool;
    async fn local(
        &self,
        local: &dyn LocalCopy,
        scope: CopyScope,
    ) -> Result<Self::Answer, LocalError>;
}

/// The longest path and query the reader sends the hub. A server refuses a
/// much longer request line with a status the reader would read as the hub
/// failing; the routes' own values are far shorter.
pub const MAX_HUB_PATH_BYTES: usize = 4096;

/// The fixed message of a read refused for its length.
const REQUEST_TOO_LONG: &str = "the request is too long";

/// Whether `account_id` can name an account on the hub's one-account
/// routes. The empty id and the ids `.` and `..` cannot: their encoded
/// segments (`%2E`, `%2E%2E`) are dot segments, which a URL resolves to
/// another route (<https://url.spec.whatwg.org/#double-dot-path-segment>).
/// An account id is `<agent>:<name>`, so no account is refused by this.
fn routable_account_id(account_id: &str) -> bool {
    !matches!(account_id, "" | "." | "..")
}

/// The percent-encoded path segment of an account id (`claude%3Awork-a`).
fn account_segment(account_id: &str) -> String {
    percent_encoding::utf8_percent_encode(account_id, percent_encoding::NON_ALPHANUMERIC)
        .to_string()
}

/// `path` with `query` encoded from its typed form; nothing the caller did
/// not name in the contract's query type can be forwarded.
fn with_query(path: &str, query: &impl serde::Serialize) -> String {
    match serde_urlencoded::to_string(query) {
        Ok(encoded) if !encoded.is_empty() => format!("{path}?{encoded}"),
        // The contract's query types always encode; an empty one has no `?`.
        _ => path.to_string(),
    }
}

/// The list route.
pub(crate) const LIST_PATH: &str = "api/v1/account-limits";
/// The stream route.
pub(crate) const EVENTS_PATH: &str = "api/v1/account-limits/events";

struct ListRoute<'a>(&'a AccountLimitsQuery);

#[async_trait]
impl Route for ListRoute<'_> {
    type Answer = AccountLimitsList;
    const ACCOUNT_SCOPED: bool = false;
    const PASSES_BAD_REQUEST: bool = false;
    fn path(&self) -> String {
        with_query(LIST_PATH, self.0)
    }
    async fn local(
        &self,
        local: &dyn LocalCopy,
        scope: CopyScope,
    ) -> Result<AccountLimitsList, LocalError> {
        local.list(self.0, scope).await
    }
}

struct AccountRoute<'a>(&'a str);

#[async_trait]
impl Route for AccountRoute<'_> {
    type Answer = AccountLimits;
    const ACCOUNT_SCOPED: bool = true;
    const PASSES_BAD_REQUEST: bool = false;
    fn path(&self) -> String {
        format!("{LIST_PATH}/{}", account_segment(self.0))
    }
    fn account_id(&self) -> Option<&str> {
        Some(self.0)
    }
    async fn local(
        &self,
        local: &dyn LocalCopy,
        scope: CopyScope,
    ) -> Result<AccountLimits, LocalError> {
        local.account(self.0, scope).await
    }
}

struct HistoryRoute<'a>(&'a str, &'a AccountLimitHistoryQuery);

#[async_trait]
impl Route for HistoryRoute<'_> {
    type Answer = AccountLimitHistory;
    const ACCOUNT_SCOPED: bool = true;
    const PASSES_BAD_REQUEST: bool = true;
    fn path(&self) -> String {
        with_query(
            &format!("{LIST_PATH}/{}/history", account_segment(self.0)),
            self.1,
        )
    }
    fn account_id(&self) -> Option<&str> {
        Some(self.0)
    }
    async fn local(
        &self,
        local: &dyn LocalCopy,
        scope: CopyScope,
    ) -> Result<AccountLimitHistory, LocalError> {
        local.history(self.0, self.1, scope).await
    }
}

/// How long past a request's deadline the reader waits for its transport
/// before it gives up on it itself. The transport bounds the request by the
/// deadline it is given and reports which failure ran it out (a
/// multi-address entry's `DeadlineExhausted` is not a single address's
/// timeout); this guard only catches a transport that does not.
pub(crate) const DEADLINE_GUARD: Duration = Duration::from_millis(250);

/// Ask the hub one route, within `timeout` (the request's deadline, which
/// the transport's address resolver is bounded by).
async fn ask_hub<R: Route>(
    route: &R,
    target: &HubTarget,
    timeout: Duration,
) -> HubOutcome<R::Answer> {
    let deadline = std::time::Instant::now() + timeout;
    let answer = match tokio::time::timeout(
        timeout + DEADLINE_GUARD,
        target
            .transport
            .get(&route.path(), ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES, deadline),
    )
    .await
    {
        Err(_) => return HubOutcome::Failed(HubFailure::Timeout),
        Ok(Err(error)) => return HubOutcome::Failed(HubFailure::of_transport(error)),
        Ok(Ok(answer)) => answer,
    };
    match answer.status {
        200..=299 => match serde_json::from_slice::<R::Answer>(&answer.body) {
            Ok(value) => HubOutcome::Answer(value),
            // A server that answers, but not with the contract.
            Err(_) => HubOutcome::Failed(HubFailure::Unsupported),
        },
        404 if R::ACCOUNT_SCOPED
            && problem_detail(&answer.body).as_deref() == Some(ACCOUNT_LIMITS_NO_SUCH_ACCOUNT) =>
        {
            HubOutcome::NotFound
        }
        400 if R::PASSES_BAD_REQUEST => HubOutcome::BadRequest,
        status => HubOutcome::Failed(HubFailure::of_status(status)),
    }
}

/// The view of a hub answer: the hub's own (`{origin: hub, as_of_ms}`) with
/// the catalog name added, or, from a hub that predates the object, `hub` as
/// of the answer's time. An upstream that itself served a marked copy keeps
/// its mark.
fn hub_view<T: CarriesView>(answer: &mut T, hub: &str, received_at_ms: i64) -> AccountLimitsView {
    let now_ms = answer.answer_now_ms().unwrap_or(received_at_ms);
    let mut view = answer.view_slot().take().unwrap_or_else(|| AccountLimitsView::hub(now_ms));
    view.hub = Some(hub.to_string());
    view
}

// ---------------------------------------------------------------------------
// The reader
// ---------------------------------------------------------------------------

/// The current outage of one hub.
#[derive(Clone, Debug)]
struct Outage {
    identity: String,
    since_ms: i64,
    failure: HubFailure,
    probing: bool,
}

struct Inner {
    resolver: HubResolver,
    local: Arc<dyn LocalCopy>,
    clock: ReaderClock,
    outage: Mutex<Option<Outage>>,
    /// Bumped whenever an outage ends, so a stream serving the fallback
    /// reconnects to the hub.
    recovered: watch::Sender<u64>,
    /// Bumped whenever an outage starts, so a stream still reading the hub
    /// (whose connection may stay open, silent, after the hub went away)
    /// turns to the fallback with every other read.
    outages: watch::Sender<u64>,
}

impl Inner {
    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn outage(&self) -> std::sync::MutexGuard<'_, Option<Outage>> {
        self.outage.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// The current outage of the hub `identity`, if any.
    fn current_outage(&self, identity: &str) -> Option<(i64, HubFailure)> {
        self.outage()
            .as_ref()
            .filter(|outage| outage.identity == identity)
            .map(|outage| (outage.since_ms, outage.failure))
    }

    /// The hub `identity` answered: its outage, if any, is over.
    fn note_success(&self, identity: &str) {
        let ended = {
            let mut outage = self.outage();
            if outage.as_ref().is_some_and(|outage| outage.identity == identity) {
                *outage = None;
                true
            } else {
                false
            }
        };
        if ended {
            self.recovered
                .send_modify(|generation| *generation = generation.wrapping_add(1));
        }
    }
}

/// The hub-view reader (module docs). Cloning shares its outage state.
#[derive(Clone)]
pub struct HubViewReader {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for HubViewReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubViewReader").finish_non_exhaustive()
    }
}

impl HubViewReader {
    /// A reader of the hub `resolver` names, falling back to `local`, on
    /// `clock`.
    pub fn new(resolver: HubResolver, local: Arc<dyn LocalCopy>, clock: ReaderClock) -> Self {
        let (recovered, _) = watch::channel(0);
        let (outages, _) = watch::channel(0);
        Self {
            inner: Arc::new(Inner {
                resolver,
                local,
                clock,
                outage: Mutex::new(None),
                recovered,
                outages,
            }),
        }
    }

    /// The hub and the settings, as the configuration says now.
    pub fn resolve(&self) -> HubResolution {
        (self.inner.resolver)()
    }

    /// The current outage of the configured hub: since when, and why. `None`
    /// while the hub answers (or none is configured).
    pub fn outage(&self) -> Option<(i64, HubFailure)> {
        self.inner.outage().as_ref().map(|outage| (outage.since_ms, outage.failure))
    }

    /// The view an answer of the local copy carries now in `mode`, for a
    /// caller that serves the local copy through its own stream (the daemon's
    /// granular local feed, for `local` and `local_only`).
    pub async fn local_copy_view(&self, mode: ReadMode) -> AccountLimitsView {
        let resolution = self.resolve();
        self.local_view(mode, &resolution).await.0
    }

    /// `GET /account-limits` for `query`.
    pub async fn list(
        &self,
        query: &AccountLimitsQuery,
        mode: ReadMode,
    ) -> Result<Viewed<AccountLimitsList>, ReadError> {
        self.read(&ListRoute(query), mode).await
    }

    /// `GET /account-limits/{account_id}`. A hub's `404` for the account is
    /// [`ReadError::NotFound`], not a fallback.
    pub async fn account(
        &self,
        account_id: &str,
        mode: ReadMode,
    ) -> Result<Viewed<AccountLimits>, ReadError> {
        self.read(&AccountRoute(account_id), mode).await
    }

    /// `GET /account-limits/{account_id}/history` for `query`.
    pub async fn history(
        &self,
        account_id: &str,
        query: &AccountLimitHistoryQuery,
        mode: ReadMode,
    ) -> Result<Viewed<AccountLimitHistory>, ReadError> {
        self.read(&HistoryRoute(account_id, query), mode).await
    }

    /// `GET /account-limits/events` for `query`: a `snapshot` carrying its
    /// view, then the hub's `window_updated`, `credentials_updated` and
    /// `device_status_updated`; on a failure a `view` and a `snapshot` of the
    /// local copy (then a fresh `snapshot` after each burst of local writes
    /// that changed what it lists), and when the hub answers again a `view`
    /// and a `snapshot` from the hub.
    /// The stream never ends by itself.
    ///
    /// A caller that takes `query` from a request checks it with
    /// [`Self::check_events_query`] first.
    pub fn events(
        &self,
        query: AccountLimitsQuery,
        mode: ReadMode,
    ) -> BoxStream<'static, StreamFrame> {
        stream::events(self.clone(), query, mode)
    }

    /// Whether [`Self::events`] can ask the hub for `query`: a query whose
    /// path would be refused by the hub is refused here, as a read refuses it
    /// ([`ReadError::BadRequest`]), so it never counts as the hub failing.
    pub fn check_events_query(query: &AccountLimitsQuery) -> Result<(), ReadError> {
        if with_query(EVENTS_PATH, query).len() > MAX_HUB_PATH_BYTES {
            return Err(ReadError::BadRequest(REQUEST_TOO_LONG.to_string()));
        }
        Ok(())
    }

    async fn read<R: Route>(
        &self,
        route: &R,
        mode: ReadMode,
    ) -> Result<Viewed<R::Answer>, ReadError> {
        // A request no hub could answer as asked is refused here, before the
        // hub is asked: its answer (or the transport's refusal of the path)
        // would otherwise count as the hub failing, and one caller's
        // malformed request would turn every read into the fallback.
        if route.account_id().is_some_and(|id| !routable_account_id(id)) {
            return Err(ReadError::NotFound);
        }
        if route.path().len() > MAX_HUB_PATH_BYTES {
            return Err(ReadError::BadRequest(REQUEST_TOO_LONG.to_string()));
        }
        let resolution = self.resolve();
        let target = match (mode, &resolution.choice) {
            (ReadMode::Hub, HubChoice::Hub(target)) => target.clone(),
            _ => {
                let (view, scope) = self.local_view(mode, &resolution).await;
                return self.serve_local(route, scope, view).await;
            }
        };
        if self.inner.current_outage(&target.identity).is_none() {
            match ask_hub(route, &target, resolution.settings.hub_timeout).await {
                HubOutcome::Answer(mut answer) => {
                    self.inner.note_success(&target.identity);
                    answer.clear_hub_local_fields();
                    let view = hub_view(&mut answer, &target.name, self.inner.now());
                    return Ok(Viewed::new(answer, view));
                }
                HubOutcome::NotFound => {
                    self.inner.note_success(&target.identity);
                    return Err(ReadError::NotFound);
                }
                HubOutcome::BadRequest => {
                    self.inner.note_success(&target.identity);
                    return Err(ReadError::BadRequest(
                        "the hub refused the request".to_string(),
                    ));
                }
                HubOutcome::Failed(failure) => self.note_failure(&target, failure),
            }
        }
        let (view, scope) = self.local_view(mode, &resolution).await;
        self.serve_local(route, scope, view).await
    }

    /// Serve `route` from the local copy with `view`.
    async fn serve_local<R: Route>(
        &self,
        route: &R,
        scope: CopyScope,
        view: AccountLimitsView,
    ) -> Result<Viewed<R::Answer>, ReadError> {
        match route.local(self.inner.local.as_ref(), scope).await {
            Ok(answer) => Ok(Viewed::new(answer, view)),
            Err(LocalError::NotFound) => Err(ReadError::NotFound),
            Err(LocalError::BadRequest(message)) => Err(ReadError::BadRequest(message)),
            Err(LocalError::Unavailable) => Err(ReadError::Unavailable),
        }
    }

    /// The view, and the rows it holds, of an answer the local copy serves
    /// under `resolution` in `mode`: `local` when asked for, `local_only`
    /// without a hub, else `local_fallback` for the current outage (an
    /// unusable configured hub starts one, `refused`).
    pub(crate) async fn local_view(
        &self,
        mode: ReadMode,
        resolution: &HubResolution,
    ) -> (AccountLimitsView, CopyScope) {
        let as_of_ms = self.inner.local.last_merged_at_ms().await;
        let hub = resolution.choice.name().map(str::to_string);
        if mode == ReadMode::Local {
            return (
                AccountLimitsView {
                    origin: view_origin::LOCAL.to_string(),
                    hub,
                    as_of_ms,
                    hub_unreachable_since_ms: None,
                    reason: Some(view_reason::FORCED_LOCAL.to_string()),
                    scope: Some(view_scope::FLEET.to_string()),
                },
                CopyScope::Fleet,
            );
        }
        let (since_ms, failure) = match &resolution.choice {
            HubChoice::NotConfigured => {
                return (
                    AccountLimitsView {
                        origin: view_origin::LOCAL_ONLY.to_string(),
                        hub: None,
                        as_of_ms,
                        hub_unreachable_since_ms: None,
                        reason: Some(view_reason::NOT_CONFIGURED.to_string()),
                        scope: None,
                    },
                    CopyScope::Fleet,
                );
            }
            HubChoice::Unusable { name } => {
                self.note_unusable(&format!("unusable:{name}"));
                self.inner
                    .current_outage(&format!("unusable:{name}"))
                    .unwrap_or((self.inner.now(), HubFailure::Refused))
            }
            // The read failed just now, or an outage was in progress.
            HubChoice::Hub(target) => self
                .inner
                .current_outage(&target.identity)
                .unwrap_or((self.inner.now(), HubFailure::Unavailable)),
        };
        let max_age_ms =
            i64::try_from(resolution.settings.fallback_max_age.as_millis()).unwrap_or(i64::MAX);
        let now = self.inner.now();
        let scope = match as_of_ms {
            Some(merged) if now.saturating_sub(merged) <= max_age_ms => CopyScope::Fleet,
            _ => CopyScope::OwnDevice,
        };
        (
            AccountLimitsView {
                origin: view_origin::LOCAL_FALLBACK.to_string(),
                hub,
                as_of_ms,
                hub_unreachable_since_ms: Some(since_ms),
                reason: Some(failure.reason().to_string()),
                scope: Some(scope.as_str().to_string()),
            },
            scope,
        )
    }

    /// Record a failure of `target`: an outage starts (or goes on, with the
    /// newer reason), and a background probe re-tries the hub until it
    /// answers.
    pub(crate) fn note_failure(&self, target: &HubTarget, failure: HubFailure) {
        let start_probe = {
            let mut outage = self.inner.outage();
            match outage.as_mut().filter(|outage| outage.identity == target.identity) {
                Some(current) => {
                    current.failure = failure;
                    !std::mem::replace(&mut current.probing, true)
                }
                None => {
                    *outage = Some(Outage {
                        identity: target.identity.clone(),
                        since_ms: self.inner.now(),
                        failure,
                        probing: true,
                    });
                    self.inner
                        .outages
                        .send_modify(|generation| *generation = generation.wrapping_add(1));
                    true
                }
            }
        };
        if start_probe {
            // Only a code: never the hub's response text.
            tracing::info!(
                hub = %target.name,
                reason = failure.reason(),
                "account limits: the hub cannot be read; serving the local copy"
            );
            spawn_probe(Arc::downgrade(&self.inner), target.identity.clone());
        }
    }

    /// The configured hub cannot be used at all: an outage with nothing to
    /// probe (the resolver is asked again on every read).
    fn note_unusable(&self, identity: &str) {
        let mut outage = self.inner.outage();
        if outage.as_ref().is_none_or(|outage| outage.identity != identity) {
            *outage = Some(Outage {
                identity: identity.to_string(),
                since_ms: self.inner.now(),
                failure: HubFailure::Refused,
                probing: false,
            });
        }
    }

    /// A receiver bumped whenever an outage ends.
    pub(crate) fn recovered(&self) -> watch::Receiver<u64> {
        self.inner.recovered.subscribe()
    }

    /// A receiver bumped whenever an outage starts.
    pub(crate) fn outages(&self) -> watch::Receiver<u64> {
        self.inner.outages.subscribe()
    }

    pub(crate) fn local(&self) -> &Arc<dyn LocalCopy> {
        &self.inner.local
    }

    pub(crate) fn note_success(&self, identity: &str) {
        self.inner.note_success(identity);
    }

    pub(crate) fn current_outage(&self, identity: &str) -> Option<(i64, HubFailure)> {
        self.inner.current_outage(identity)
    }
}

/// Re-try the hub `identity` in the background, 1 s, 2 s, 4 s, … up to 30 s
/// apart, until it answers (the outage ends), the configuration names
/// another hub (the outage is dropped), or the reader is gone.
fn spawn_probe(inner: Weak<Inner>, identity: String) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        // No runtime: the outage stays until a read outside it; reads are
        // async, so this does not happen in practice.
        return;
    };
    runtime.spawn(async move {
        let mut wait = INITIAL_PROBE_BACKOFF;
        loop {
            tokio::time::sleep(wait).await;
            let Some(inner) = inner.upgrade() else { return };
            let resolution = (inner.resolver)();
            let target = match resolution.choice {
                HubChoice::Hub(target) if target.identity == identity => target,
                _ => {
                    // The configuration changed: this hub's outage is moot.
                    inner.note_success(&identity);
                    return;
                }
            };
            match probe_hub(&target, resolution.settings.hub_timeout).await {
                HubOutcome::Failed(failure) => {
                    if let Some(outage) =
                        inner.outage().as_mut().filter(|outage| outage.identity == identity)
                    {
                        outage.failure = failure;
                    }
                }
                _ => {
                    tracing::info!(hub = %target.name, "account limits: the hub answers again");
                    inner.note_success(&identity);
                    return;
                }
            }
            wait = (wait * 2).min(MAX_PROBE_BACKOFF);
        }
    });
}

/// One probe of the hub ([`PROBE_PATH`]): an answer ends the outage. The
/// answer's body is not read beyond its status; a `2xx` proves the hub
/// serves this credential's `account-limits` reads. A `404` (a hub without
/// the route) falls back to one list read.
async fn probe_hub(target: &HubTarget, timeout: Duration) -> HubOutcome<()> {
    let deadline = std::time::Instant::now() + timeout;
    let answer = match tokio::time::timeout(
        timeout + DEADLINE_GUARD,
        target.transport.get(PROBE_PATH, PROBE_ANSWER_MAX_BYTES, deadline),
    )
    .await
    {
        Err(_) => return HubOutcome::Failed(HubFailure::Timeout),
        Ok(Err(error)) => return HubOutcome::Failed(HubFailure::of_transport(error)),
        Ok(Ok(answer)) => answer,
    };
    match answer.status {
        200..=299 => HubOutcome::Answer(()),
        404 => {
            let query = AccountLimitsQuery::default();
            match ask_hub(&ListRoute(&query), target, timeout).await {
                HubOutcome::Failed(failure) => HubOutcome::Failed(failure),
                _ => HubOutcome::Answer(()),
            }
        }
        status => HubOutcome::Failed(HubFailure::of_status(status)),
    }
}

#[cfg(test)]
mod tests {
    //! The reader's outcome-to-view mapping, as a property over every outcome.
    //!
    //! # Mocks
    //!
    //! `ScriptedHub` stands in for the hub's transport and `MemoryCopy` for
    //! the local copy. The property is about what the reader does with each
    //! outcome (an answer, each failure, a forced local read, no hub), and
    //! several outcomes cannot be produced by a real hub on demand (an answer
    //! that never comes, one above the size bound, a body that is not the
    //! contract); each side's data carries a marker, so the test can tell
    //! where an answer's rows came from. The same failures are produced by a
    //! real `ah-rest-server` hub in `tests/reader_failures.rs`, and by real
    //! processes in `ah-cli/tests/account_limits_hub_view.rs`.

    use super::*;
    use ah_rest_client::event_stream::{SseEvent, SseItem};
    use futures::StreamExt as _;
    use proptest::prelude::*;

    const HUB_ACCOUNT: &str = "claude:al40-hub-marker";
    const LOCAL_ACCOUNT: &str = "claude:al40-local-marker";
    const HUB_DEVICE: &str = "al40-hub-device";
    const LOCAL_DEVICE: &str = "al40-local-device";

    /// What the scripted hub does with every request.
    #[derive(Clone, Copy, Debug)]
    enum Script {
        Answer,
        Status(u16),
        Unreachable,
        Stall,
        TooLarge,
        NotTheContract,
        RenewalRefused,
        /// AL49: every address of a multi-address entry refused.
        AllAddressesRefused,
        /// AL49: the deadline ran out before any address answered.
        DeadlineExhausted,
    }

    fn account_json(account_id: &str) -> serde_json::Value {
        let (agent, name) = account_id.split_once(':').unwrap();
        serde_json::json!({
            "account_id": account_id, "agent": agent, "name": name,
            "limit_provider": "anthropic", "plan_tier": null, "signed_in": "unknown",
            "availability": {"state": "unknown", "stale": false},
            "windows": [], "credentials": [], "collectors": [], "no_limit_source": false
        })
    }

    fn list_json(account_id: &str, now_ms: i64, view: bool) -> serde_json::Value {
        let mut list =
            serde_json::json!({"now_ms": now_ms, "accounts": [account_json(account_id)]});
        if view {
            list["view"] = serde_json::json!({"origin": "hub", "as_of_ms": now_ms});
            // The hub's own sync status must not reach the reader's caller.
            list["sync_status"] = serde_json::json!({"state": "local"});
        }
        list
    }

    fn history_json(device: &str, now_ms: i64) -> serde_json::Value {
        serde_json::json!({
            "now_ms": now_ms, "account_id": HUB_ACCOUNT, "window_kind": "rolling_5h",
            "scope": "", "limit": 1000, "truncated": false,
            "rows": [{
                "observed_at_ms": now_ms, "label": null, "used_percent": 10.0, "used": null,
                "limit_value": null, "unit": null, "status": "ok", "reset_at_ms": null,
                "window_seconds": null, "source": "proxy_header", "source_detail": null,
                "device_id": device, "observation_id": "01JAAAAAAAAAAAAAAAAAAAAAAA",
                "future_skew": false
            }]
        })
    }

    struct ScriptedHub {
        script: Script,
    }

    #[async_trait]
    impl HubTransport for ScriptedHub {
        async fn get(
            &self,
            path: &str,
            _max_bytes: usize,
            _deadline: std::time::Instant,
        ) -> Result<HubAnswer, TransportError> {
            let body = match self.script {
                Script::Answer if path.contains("/history") => history_json(HUB_DEVICE, 1_000),
                Script::Answer if path.starts_with(&format!("{LIST_PATH}/")) => {
                    account_json(HUB_ACCOUNT)
                }
                Script::Answer => list_json(HUB_ACCOUNT, 1_000, true),
                Script::Status(status) => {
                    return Ok(HubAnswer {
                        status,
                        body: br#"{"title":"x","detail":"from the hub, not a reason"}"#.to_vec(),
                    });
                }
                Script::Unreachable => return Err(TransportError::Unreachable),
                Script::Stall => std::future::pending().await,
                Script::TooLarge => return Err(TransportError::TooLarge),
                Script::NotTheContract => {
                    return Ok(HubAnswer {
                        status: 200,
                        body: b"<html>not a hub</html>".to_vec(),
                    });
                }
                Script::RenewalRefused => return Err(TransportError::Refused),
                Script::AllAddressesRefused => return Err(TransportError::AllAddressesRefused),
                Script::DeadlineExhausted => return Err(TransportError::DeadlineExhausted),
            };
            Ok(HubAnswer {
                status: 200,
                body: serde_json::to_vec(&body).unwrap(),
            })
        }

        async fn stream(
            &self,
            _path: &str,
            _max_event_bytes: usize,
            _deadline: std::time::Instant,
        ) -> Result<HubEventStream, TransportError> {
            let event = |name: &str, data: String| -> Result<SseItem, TransportError> {
                Ok(SseItem::Event(SseEvent {
                    event: Some(name.to_string()),
                    data,
                    id: None,
                }))
            };
            match self.script {
                Script::Answer => {
                    let items: Vec<Result<SseItem, TransportError>> = vec![
                        Ok(SseItem::Comment("keep-alive".to_string())),
                        event("snapshot", list_json(HUB_ACCOUNT, 1_000, true).to_string()),
                        event("sync_status", r#"{"state":"local"}"#.to_string()),
                    ];
                    Ok(Box::pin(
                        futures::stream::iter(items).chain(futures::stream::pending()),
                    ))
                }
                Script::Status(status) => Err(TransportError::Status(status)),
                Script::Unreachable => Err(TransportError::Unreachable),
                Script::Stall => std::future::pending().await,
                Script::TooLarge => Err(TransportError::TooLarge),
                Script::NotTheContract => Ok(Box::pin(futures::stream::iter(vec![event(
                    "snapshot",
                    "<html>".to_string(),
                )]))),
                Script::RenewalRefused => Err(TransportError::Refused),
                Script::AllAddressesRefused => Err(TransportError::AllAddressesRefused),
                Script::DeadlineExhausted => Err(TransportError::DeadlineExhausted),
            }
        }
    }

    /// A local copy whose rows are all `LOCAL_DEVICE`'s.
    struct MemoryCopy {
        merged_at_ms: Option<i64>,
    }

    #[async_trait]
    impl LocalCopy for MemoryCopy {
        async fn list(
            &self,
            _query: &AccountLimitsQuery,
            _scope: CopyScope,
        ) -> Result<AccountLimitsList, LocalError> {
            Ok(serde_json::from_value(list_json(LOCAL_ACCOUNT, 2_000, false)).unwrap())
        }
        async fn account(
            &self,
            _account_id: &str,
            _scope: CopyScope,
        ) -> Result<AccountLimits, LocalError> {
            Ok(serde_json::from_value(account_json(LOCAL_ACCOUNT)).unwrap())
        }
        async fn history(
            &self,
            _account_id: &str,
            _query: &AccountLimitHistoryQuery,
            _scope: CopyScope,
        ) -> Result<AccountLimitHistory, LocalError> {
            Ok(serde_json::from_value(history_json(LOCAL_DEVICE, 2_000)).unwrap())
        }
        async fn last_merged_at_ms(&self) -> Option<i64> {
            self.merged_at_ms
        }
        fn changes(&self) -> Option<BoxStream<'static, ()>> {
            None
        }
    }

    /// Where the reader is pointed.
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Hub(Script),
        Forced(Script),
        NoHub,
        Unusable,
    }

    fn script() -> impl Strategy<Value = Script> {
        prop_oneof![
            Just(Script::Answer),
            prop::sample::select(vec![400u16, 401, 403, 404, 409, 429, 500, 502, 503])
                .prop_map(Script::Status),
            Just(Script::Unreachable),
            Just(Script::Stall),
            Just(Script::TooLarge),
            Just(Script::NotTheContract),
            Just(Script::RenewalRefused),
            Just(Script::AllAddressesRefused),
            Just(Script::DeadlineExhausted),
        ]
    }

    fn case() -> impl Strategy<Value = Case> {
        prop_oneof![
            script().prop_map(Case::Hub),
            script().prop_map(Case::Forced),
            Just(Case::NoHub),
            Just(Case::Unusable),
        ]
    }

    fn reader(case: Case, merged_at_ms: Option<i64>) -> (HubViewReader, ReadMode) {
        let (choice, mode) = match case {
            Case::Hub(script) | Case::Forced(script) => (
                HubChoice::Hub(HubTarget {
                    name: "hub-a".to_string(),
                    identity: "hub-a".to_string(),
                    transport: Arc::new(ScriptedHub { script }),
                }),
                if matches!(case, Case::Forced(_)) {
                    ReadMode::Local
                } else {
                    ReadMode::Hub
                },
            ),
            Case::NoHub => (HubChoice::NotConfigured, ReadMode::Hub),
            Case::Unusable => (
                HubChoice::Unusable {
                    name: "hub-a".to_string(),
                },
                ReadMode::Hub,
            ),
        };
        let resolution = HubResolution {
            choice,
            settings: ReaderSettings {
                hub_timeout: Duration::from_millis(100),
                fallback_max_age: Duration::from_secs(3600),
            },
        };
        let reader = HubViewReader::new(
            Arc::new(move || resolution.clone()),
            Arc::new(MemoryCopy { merged_at_ms }),
            Arc::new(|| 10_000),
        );
        (reader, mode)
    }

    /// The answer's encoded `view` and whether its data is the hub's.
    fn check<T: CarriesView + serde::Serialize>(
        answer: &Viewed<T>,
        is_hub_data: impl Fn(&T) -> bool,
        is_local_data: impl Fn(&T) -> bool,
    ) -> Result<(), TestCaseError> {
        let encoded = serde_json::to_value(answer.value()).unwrap();
        let view: AccountLimitsView = serde_json::from_value(encoded["view"].clone())
            .map_err(|_| TestCaseError::fail(format!("no view in {encoded}")))?;
        prop_assert_eq!(&view, answer.view());
        prop_assert!(is_hub_data(answer.value()) != is_local_data(answer.value()));
        if is_local_data(answer.value()) {
            prop_assert_ne!(view.origin.as_str(), view_origin::HUB);
            prop_assert!(view.reason.is_some());
            if view.origin == view_origin::LOCAL_FALLBACK {
                prop_assert!(view.hub_unreachable_since_ms.is_some());
                prop_assert!(view.scope.is_some());
            }
        } else {
            prop_assert_eq!(view.origin.as_str(), view_origin::HUB);
            prop_assert_eq!(view.hub.as_deref(), Some("hub-a"));
        }
        // No reason carries the hub's response text.
        prop_assert!(!encoded.to_string().contains("not a reason"));
        Ok(())
    }

    fn list_is(account: &'static str) -> impl Fn(&AccountLimitsList) -> bool {
        move |list| list.accounts.iter().any(|a| a.account_id == account)
    }

    async fn run_case(case: Case, merged_at_ms: Option<i64>) -> Result<(), TestCaseError> {
        let (reader, mode) = reader(case, merged_at_ms);
        let query = AccountLimitsQuery::default();
        // Twice: the second read of an outage is served without the hub.
        for _ in 0..2 {
            let list = reader.list(&query, mode).await.expect("a list");
            check(&list, list_is(HUB_ACCOUNT), list_is(LOCAL_ACCOUNT))?;
            prop_assert!(list.value().sync_status.is_none());
            match reader.account(HUB_ACCOUNT, mode).await {
                Ok(account) => check(
                    &account,
                    |a| a.account_id == HUB_ACCOUNT,
                    |a| a.account_id == LOCAL_ACCOUNT,
                )?,
                Err(error) => prop_assert!(false, "account: {error:?}"),
            }
            match reader.history(HUB_ACCOUNT, &AccountLimitHistoryQuery::default(), mode).await {
                Ok(history) => check(
                    &history,
                    |h| h.rows.iter().all(|row| row.device_id == HUB_DEVICE),
                    |h| h.rows.iter().all(|row| row.device_id == LOCAL_DEVICE),
                )?,
                // A hub's 400 for the history is passed on, not replaced.
                Err(ReadError::BadRequest(_)) => {
                    prop_assert!(matches!(case, Case::Hub(Script::Status(400))))
                }
                Err(error) => prop_assert!(false, "history: {error:?}"),
            }
        }
        // The stream: every frame up to the first snapshot, and the snapshot
        // carries its view.
        let mut events = reader.events(query, mode);
        let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.next().await {
                    Some(StreamFrame::Snapshot(snapshot)) => return Some(snapshot),
                    Some(StreamFrame::View(_)) => {}
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await
        .expect("a snapshot within 5 s")
        .expect("the stream does not end");
        check(&snapshot, list_is(HUB_ACCOUNT), list_is(LOCAL_ACCOUNT))?;
        prop_assert!(snapshot.value().sync_status.is_none());
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

        /// Milestone AL40: whatever the hub does, every answer and stream
        /// snapshot carries a view, and every one whose data came from the
        /// local copy has an origin other than `hub`.
        #[test]
        fn test_al40_no_answer_leaves_the_reader_without_a_view(
            case in case(),
            merged in prop::option::of(0i64..10_000),
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(run_case(case, merged))?;
        }
    }

    /// The scope of the fallback follows the copy's age: a merge within
    /// `fallback-max-age` is the fleet copy, an older or missing one this
    /// device's rows only. A forced local read is always the fleet copy.
    #[tokio::test]
    async fn the_fallback_scope_follows_the_copys_age() {
        for (merged, expected) in [
            (Some(9_000), view_scope::FLEET),
            (Some(10_000 - 3_600_000 - 1), view_scope::OWN_DEVICE),
            (None, view_scope::OWN_DEVICE),
        ] {
            let (reader, mode) = reader(Case::Hub(Script::Unreachable), merged);
            let list = reader.list(&AccountLimitsQuery::default(), mode).await.unwrap();
            assert_eq!(list.view().scope.as_deref(), Some(expected), "{merged:?}");
            assert_eq!(
                list.view().reason.as_deref(),
                Some(view_reason::UNREACHABLE)
            );
            let (reader, mode) = reader_forced(merged);
            let list = reader.list(&AccountLimitsQuery::default(), mode).await.unwrap();
            assert_eq!(list.view().scope.as_deref(), Some(view_scope::FLEET));
        }
    }

    fn reader_forced(merged: Option<i64>) -> (HubViewReader, ReadMode) {
        reader(Case::Forced(Script::Answer), merged)
    }

    /// Each failure has its reason, from the fixed vocabulary.
    #[tokio::test]
    async fn each_failure_has_its_reason() {
        for (script, reason) in [
            (Script::Unreachable, view_reason::UNREACHABLE),
            (Script::Stall, view_reason::TIMEOUT),
            (Script::Status(401), view_reason::REFUSED),
            (Script::Status(403), view_reason::REFUSED),
            (Script::RenewalRefused, view_reason::REFUSED),
            (Script::Status(500), view_reason::UNAVAILABLE),
            (Script::TooLarge, view_reason::UNAVAILABLE),
            (Script::Status(404), view_reason::UNSUPPORTED),
            (Script::Status(503), view_reason::UNSUPPORTED),
            (Script::NotTheContract, view_reason::UNSUPPORTED),
            // AL49: a multi-address entry's typed outcomes, two reasons.
            (
                Script::AllAddressesRefused,
                view_reason::ALL_ADDRESSES_UNREACHABLE,
            ),
            (
                Script::DeadlineExhausted,
                view_reason::ALL_ADDRESSES_TIMEOUT,
            ),
        ] {
            let (reader, mode) = reader(Case::Hub(script), Some(9_000));
            let list = reader.list(&AccountLimitsQuery::default(), mode).await.unwrap();
            assert_eq!(list.view().reason.as_deref(), Some(reason), "{script:?}");
            assert_eq!(list.view().origin, view_origin::LOCAL_FALLBACK);
            assert_eq!(list.view().hub_unreachable_since_ms, Some(10_000));
        }
        let (reader, mode) = reader(Case::NoHub, None);
        let list = reader.list(&AccountLimitsQuery::default(), mode).await.unwrap();
        assert_eq!(list.view().origin, view_origin::LOCAL_ONLY);
        assert_eq!(
            list.view().reason.as_deref(),
            Some(view_reason::NOT_CONFIGURED)
        );
        assert_eq!(list.view().hub, None);
    }

    /// A local copy whose content and write notifications the test drives.
    struct DrivenCopy {
        account: std::sync::Mutex<&'static str>,
        changes: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>,
    }

    #[async_trait]
    impl LocalCopy for DrivenCopy {
        async fn list(
            &self,
            _query: &AccountLimitsQuery,
            _scope: CopyScope,
        ) -> Result<AccountLimitsList, LocalError> {
            let account = *self.account.lock().unwrap();
            Ok(serde_json::from_value(list_json(account, 2_000, false)).unwrap())
        }
        async fn account(&self, _: &str, _: CopyScope) -> Result<AccountLimits, LocalError> {
            Err(LocalError::NotFound)
        }
        async fn history(
            &self,
            _: &str,
            _: &AccountLimitHistoryQuery,
            _: CopyScope,
        ) -> Result<AccountLimitHistory, LocalError> {
            Err(LocalError::NotFound)
        }
        async fn last_merged_at_ms(&self) -> Option<i64> {
            Some(9_000)
        }
        fn changes(&self) -> Option<BoxStream<'static, ()>> {
            let receiver = self.changes.lock().unwrap().take()?;
            Some(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move { receiver.recv().await.map(|()| ((), receiver)) },
            )))
        }
    }

    /// A stream serving the local copy sends a fresh snapshot after a write
    /// that changed what it lists, and none after a write that changed
    /// nothing it shows (the sync worker writes its cursor after every round,
    /// and each write notifies).
    #[tokio::test]
    async fn the_fallback_stream_sends_a_snapshot_only_for_a_change() {
        let (notify, receiver) = tokio::sync::mpsc::unbounded_channel();
        let copy = Arc::new(DrivenCopy {
            account: std::sync::Mutex::new(LOCAL_ACCOUNT),
            changes: std::sync::Mutex::new(Some(receiver)),
        });
        let resolution = HubResolution {
            choice: HubChoice::NotConfigured,
            settings: ReaderSettings::default(),
        };
        let reader = HubViewReader::new(
            Arc::new(move || resolution.clone()),
            copy.clone(),
            Arc::new(|| 10_000),
        );
        let mut events = reader.events(AccountLimitsQuery::default(), ReadMode::Hub);
        async fn next(
            events: &mut BoxStream<'static, StreamFrame>,
        ) -> Result<Option<StreamFrame>, tokio::time::error::Elapsed> {
            tokio::time::timeout(Duration::from_secs(2), events.next()).await
        }
        let first = next(&mut events).await.expect("the first snapshot").expect("a frame");
        assert!(matches!(first, StreamFrame::Snapshot(_)), "{first:?}");

        for _ in 0..3 {
            notify.send(()).unwrap();
        }
        let quiet = next(&mut events).await;
        assert!(
            quiet.is_err(),
            "a write that changed nothing sends no snapshot: {quiet:?}"
        );

        *copy.account.lock().unwrap() = HUB_ACCOUNT;
        notify.send(()).unwrap();
        match next(&mut events).await.expect("a snapshot of the change") {
            Some(StreamFrame::Snapshot(list)) => {
                assert_eq!(list.value().accounts[0].account_id, HUB_ACCOUNT);
                assert_eq!(list.view().origin, view_origin::LOCAL_ONLY);
            }
            other => panic!("{other:?}"),
        }
    }

    /// The query is encoded from its typed form, and an account id is one
    /// path segment.
    #[test]
    fn paths_are_built_from_typed_values() {
        let query = AccountLimitsQuery {
            provider: Some("anthropic".to_string()),
            agent: None,
            sort: Some(ah_rest_api_contract::AccountLimitsSort::Provider),
            changed_since: Some(5),
        };
        assert_eq!(
            ListRoute(&query).path(),
            "api/v1/account-limits?provider=anthropic&sort=provider&changed_since=5"
        );
        assert_eq!(
            AccountRoute("claude:work/../a?b").path(),
            "api/v1/account-limits/claude%3Awork%2F%2E%2E%2Fa%3Fb"
        );
    }

    /// A hub that is slow on the list (it never answers within the
    /// timeout, as the 2026-12-01 hub took about 40 s a read) and fast on
    /// the probe route, which fails or answers as the test says. It counts
    /// the reads of each.
    #[derive(Default)]
    struct SlowListHub {
        list_reads: std::sync::atomic::AtomicUsize,
        probe_reads: std::sync::atomic::AtomicUsize,
        probe_answers: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl HubTransport for SlowListHub {
        async fn get(
            &self,
            path: &str,
            _max_bytes: usize,
            _deadline: std::time::Instant,
        ) -> Result<HubAnswer, TransportError> {
            use std::sync::atomic::Ordering;
            if path == PROBE_PATH {
                self.probe_reads.fetch_add(1, Ordering::SeqCst);
                return Ok(if self.probe_answers.load(Ordering::SeqCst) {
                    HubAnswer {
                        status: 200,
                        body: br#"{"now_ms":1000,"windows":[]}"#.to_vec(),
                    }
                } else {
                    HubAnswer {
                        status: 503,
                        body: Vec::new(),
                    }
                });
            }
            if path.starts_with(LIST_PATH) {
                self.list_reads.fetch_add(1, Ordering::SeqCst);
            }
            std::future::pending().await
        }

        async fn stream(
            &self,
            _path: &str,
            _max_event_bytes: usize,
            _deadline: std::time::Instant,
        ) -> Result<HubEventStream, TransportError> {
            Err(TransportError::Unreachable)
        }
    }

    /// OBS-M16's hub volume review (h2): during an outage the probe reads
    /// the cheap route, never the list, so a slow hub gets no full list
    /// reads from it; the outage ends on the probe's answer.
    #[tokio::test(start_paused = true)]
    async fn the_outage_probe_never_reads_the_list_and_its_answer_ends_the_outage() {
        use std::sync::atomic::Ordering;
        let hub = Arc::new(SlowListHub::default());
        let resolution = HubResolution {
            choice: HubChoice::Hub(HubTarget {
                name: "hub-a".to_string(),
                identity: "hub-a".to_string(),
                transport: hub.clone(),
            }),
            settings: ReaderSettings {
                hub_timeout: Duration::from_secs(3),
                fallback_max_age: Duration::from_secs(3600),
            },
        };
        let reader = HubViewReader::new(
            Arc::new(move || resolution.clone()),
            Arc::new(MemoryCopy {
                merged_at_ms: Some(9_000),
            }),
            Arc::new(|| 10_000),
        );

        // The slow list read times out: the local copy answers, an outage starts.
        let answer = reader
            .list(&AccountLimitsQuery::default(), ReadMode::Hub)
            .await
            .expect("the local copy answers");
        assert_eq!(answer.view().origin, view_origin::LOCAL_FALLBACK);
        assert!(reader.outage().is_some(), "an outage started");
        assert_eq!(hub.list_reads.load(Ordering::SeqCst), 1);

        // Two minutes of a failing hub: the probe backs off as before
        // (1, 2, 4, ... 30 s) and never reads the list.
        tokio::time::sleep(Duration::from_secs(120)).await;
        let probes = hub.probe_reads.load(Ordering::SeqCst);
        assert!((5..=10).contains(&probes), "{probes} probes in two minutes");
        assert_eq!(
            hub.list_reads.load(Ordering::SeqCst),
            1,
            "the probe read the list"
        );
        assert!(
            reader.outage().is_some(),
            "a failing probe keeps the outage"
        );

        // The probe route answers: the outage ends, still with no list read.
        hub.probe_answers.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(31)).await;
        assert!(
            reader.outage().is_none(),
            "the probe's answer ended the outage"
        );
        assert_eq!(hub.list_reads.load(Ordering::SeqCst), 1);
    }

    /// A hub that predates the probe route (`404`) is probed with the list,
    /// so its outage still ends.
    #[tokio::test(start_paused = true)]
    async fn a_hub_without_the_probe_route_is_probed_with_the_list() {
        struct OldHub {
            list_reads: std::sync::atomic::AtomicUsize,
        }
        #[async_trait]
        impl HubTransport for OldHub {
            async fn get(
                &self,
                path: &str,
                _max_bytes: usize,
                _deadline: std::time::Instant,
            ) -> Result<HubAnswer, TransportError> {
                if path == PROBE_PATH {
                    return Ok(HubAnswer {
                        status: 404,
                        body: Vec::new(),
                    });
                }
                let n = self.list_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    // The first read fails, which starts the outage.
                    return Err(TransportError::Unreachable);
                }
                Ok(HubAnswer {
                    status: 200,
                    body: serde_json::to_vec(&list_json(HUB_ACCOUNT, 1_000, true)).unwrap(),
                })
            }
            async fn stream(
                &self,
                _path: &str,
                _max_event_bytes: usize,
                _deadline: std::time::Instant,
            ) -> Result<HubEventStream, TransportError> {
                Err(TransportError::Unreachable)
            }
        }
        let hub = Arc::new(OldHub {
            list_reads: std::sync::atomic::AtomicUsize::new(0),
        });
        let resolution = HubResolution {
            choice: HubChoice::Hub(HubTarget {
                name: "hub-a".to_string(),
                identity: "hub-a".to_string(),
                transport: hub.clone(),
            }),
            settings: ReaderSettings {
                hub_timeout: Duration::from_secs(3),
                fallback_max_age: Duration::from_secs(3600),
            },
        };
        let reader = HubViewReader::new(
            Arc::new(move || resolution.clone()),
            Arc::new(MemoryCopy {
                merged_at_ms: Some(9_000),
            }),
            Arc::new(|| 10_000),
        );
        let _ = reader.list(&AccountLimitsQuery::default(), ReadMode::Hub).await;
        assert!(reader.outage().is_some());
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(reader.outage().is_none(), "the list probe ended the outage");
    }
}
