// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local daemon's persistent upstream connection pool
//! (Federated-Remote-Daemon M1, `specs/Remote-Mode.md` §3.1,
//! `specs/Auto-Daemonization.md` § "Daemon as local proxy and fleet connection
//! broker").
//!
//! For every **enabled** `[servers.<name>]` catalog entry the pool holds one
//! authenticated [`RestClient`] whose HTTP transport is built for a single
//! long-lived connection ([`PersistentTransport`]):
//!
//! - over `https://` the connection negotiates HTTP/2 through ALPN; over
//!   `http://` it speaks HTTP/2 with prior knowledge (h2c, which every
//!   `ah server` accepts), falling back to HTTP/1.1 keep-alive for that
//!   connection attempt when the server answers in HTTP/1.1 only;
//! - one long-lived Server-Sent Events stream ([`ServerPoolConfig::stream_path`],
//!   by default the server's tray-metrics stream) rides that connection. Its
//!   frames feed the desktop tray's multi-server aggregator
//!   ([`UpstreamObserver`]) and their arrival is the pool's first liveness
//!   signal; a stream silent for [`ServerPoolConfig::stream_idle_timeout`] is
//!   treated as dead;
//! - a health probe (`GET /api/v1/healthz`) every
//!   [`ServerPoolConfig::probe_interval`] is the second liveness signal, and
//!   HTTP/2 PING keep-alives the third;
//! - every other request a local caller sends to that server (through
//!   [`ServerConnectionPool::client`]) shares the same connection: with HTTP/2
//!   they are multiplexed onto it, so no request opens a new TCP/TLS
//!   connection.
//!
//! An entry may name further addresses of the same hub (`fallback_urls`,
//! Self-Hosted-Fleet.md §3.10). Each connection attempt opens the stream at the
//! first address that answers, in the order `url`, then the fallbacks. While a
//! fallback serves, `url` is re-probed on the re-probe interval, and the pool
//! reconnects there once it answers. The server stays online through that switch.
//! In a multi-address entry each address's connection establishment is capped at
//! [`ServerPoolConfig::address_attempt_cap`] (OQ-SF2), so a dead address moves the
//! walk on quickly. A single-address entry keeps its own connect timeout,
//! [`ServerPoolConfig::single_address_connect_timeout`]. A connected address that
//! is slow to answer is not moved past:
//! its response headers may take until the connect deadline
//! ([`ServerPoolConfig::connect_deadline`], OQ-SF3).
//!
//! When the connection drops the pool marks the server offline, publishes a
//! presence change ([`PoolEvent::Presence`], [`UpstreamObserver::presence_changed`])
//! and reconnects after an exponential, jittered, capped backoff
//! ([`BackoffPolicy`]). The backoff resets only once a connection has proved
//! stable ([`ServerPoolConfig::stability_window`]), so a server that accepts
//! connections and drops them at once is retried ever more slowly, up to the
//! cap, instead of once per initial delay. Its state is readable at any time as
//! [`ServerConnectionStatus`] rows ([`ServerConnectionPool::status`]), which the
//! daemon serves over its control socket (`GetServerConnections`).
//!
//! The catalog is reconciled at startup, on every `servers` config reload
//! ([`ah_rest_server::connected_servers::ServersCatalogObserver`]) and by a
//! periodic re-read of the catalog file ([`ServerConnectionPool::watch_catalog_file`]),
//! so adding, removing, enabling or disabling a server takes effect without a
//! restart.
//!
//! Credentials come from an injected [`UpstreamResolver`] (the CLI's
//! `server_access::resolve_server_access`: the stored `ah login` session with
//! its renewal, then the catalog's API key). The pool never logs or reports a
//! credential: errors are rendered without URLs or headers, and reported URLs
//! drop any userinfo.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use ah_config_types::server::{
    AddressFailure, AddressSelector, DEFAULT_ADDRESS_ATTEMPT_CAP, DEFAULT_REPROBE_INTERVAL,
    ServerEntry,
};
use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{
    AuthConfig, CredentialRenewal, HttpVersionPreference, PersistentTransport, RestClient,
    RestClientError,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

/// The long-lived stream the pool holds per server: the tray-metrics feed,
/// which every `ah server` serves and which emits a frame every two seconds.
pub const DEFAULT_STREAM_PATH: &str = "/api/v1/metrics/tokens?scope=fleet";
/// The health probe: the unauthenticated liveness endpoint of every server.
pub const DEFAULT_PROBE_PATH: &str = "/api/v1/healthz";

/// The `code` a hub answers a device credential with outside enrolment
/// (`403 {"code": "user_login_required"}`, `specs/Hub-User-Login.md`
/// HUL-AREQ1).
const USER_LOGIN_REQUIRED_CODE: &str = "\"user_login_required\"";

const EVENT_CHANNEL_CAPACITY: usize = 256;

// ---------------------------------------------------------------------------
// Backoff
// ---------------------------------------------------------------------------

/// Exponential reconnect backoff with jitter and a cap.
///
/// The delay before retry `n` (1-based) is `initial · 2^(n-1)`, multiplied by
/// a uniformly random factor in `[1 - jitter, 1 + jitter)` and then capped at
/// `max`. Jitter spreads the reconnects of many workstations after a hub
/// restart, so they do not arrive in lock-step
/// (<https://aws.amazon.com/builders-library/timeouts-retries-and-backoff-with-jitter/>).
///
/// `n` counts the drops and failed attempts since the last *stable*
/// connection, not since the last successful connect: see
/// [`ServerPoolConfig::stability_window`].
#[derive(Debug, Clone, PartialEq)]
pub struct BackoffPolicy {
    pub initial: Duration,
    pub max: Duration,
    /// Fraction of the delay randomized either way; clamped to `[0, 1]`.
    pub jitter: f64,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
            jitter: 0.2,
        }
    }
}

impl BackoffPolicy {
    /// The un-jittered delay before retry `attempt` (1-based), capped at `max`.
    pub fn base_delay(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(31);
        let factor = 1u32 << shift;
        self.initial.checked_mul(factor).unwrap_or(self.max).min(self.max)
    }

    /// The delay before retry `attempt`, jittered by `unit` (a sample of
    /// `[0, 1)`), never above `max`.
    pub fn delay(&self, attempt: u32, unit: f64) -> Duration {
        let jitter = self.jitter.clamp(0.0, 1.0);
        let unit = unit.clamp(0.0, 1.0);
        let factor = 1.0 + jitter * (2.0 * unit - 1.0);
        self.base_delay(attempt).mul_f64(factor.max(0.0)).min(self.max)
    }

    /// The range [`Self::delay`] can return for `attempt`.
    pub fn bounds(&self, attempt: u32) -> (Duration, Duration) {
        let jitter = self.jitter.clamp(0.0, 1.0);
        let base = self.base_delay(attempt);
        (
            base.mul_f64(1.0 - jitter).min(self.max),
            base.mul_f64(1.0 + jitter).min(self.max),
        )
    }
}

/// SplitMix64 (<https://prng.di.unimi.it/splitmix64.c>): a tiny, well-mixed
/// generator for backoff jitter. Not cryptographic, and it need not be.
pub(crate) struct Jitter(u64);

impl Jitter {
    pub(crate) fn seeded(name: &str, generation: u64) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        name.hash(&mut hasher);
        generation.hash(&mut hasher);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Self(hasher.finish() ^ now)
    }

    /// A sample of `[0, 1)`.
    pub(crate) fn next_unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
}

// ---------------------------------------------------------------------------
// Configuration, resolution, observers
// ---------------------------------------------------------------------------

/// Tuning of the pool. [`Default`] is the production setting; tests shorten it.
#[derive(Debug, Clone)]
pub struct ServerPoolConfig {
    pub backoff: BackoffPolicy,
    /// How often the health probe runs while a server is online.
    pub probe_interval: Duration,
    /// How long one probe may take before the connection counts as dead.
    pub probe_timeout: Duration,
    /// The longest the stream may stay silent (no event, no keep-alive
    /// comment) before the connection counts as dead. Servers send a frame
    /// every 2 s and a keep-alive every 15 s.
    pub stream_idle_timeout: Duration,
    /// How long a connection must stay up before it counts as stable and
    /// resets the reconnect backoff. It counts as stable at the first stream
    /// event or successful health probe that arrives at least this long after
    /// it came online. A connection that drops sooner — a server that accepts
    /// and closes at once, or crashes on every connect — does not reset the
    /// backoff, so its retries keep doubling up to [`BackoffPolicy::max`]
    /// instead of running once per [`BackoffPolicy::initial`] forever.
    ///
    /// The default, 10 s, is five stream frames (servers send one every 2 s)
    /// and is shorter than the 15 s probe interval, so a healthy server is
    /// recognized at its first frame after 10 s, and one without a stream at
    /// its first probe.
    pub stability_window: Duration,
    /// How often a server that stays unreachable is reported again at WARN
    /// (`upstream_server_reconnect_failed`, with the outage so far). The
    /// failures in between are DEBUG (specs/Fleet-Observability.md
    /// FOBS-AREQ14).
    pub offline_report_interval: Duration,
    /// Transport settings; [`PersistentTransport::version`] is chosen per URL
    /// by the pool and ignored here.
    pub transport: PersistentTransport,
    /// Path of the long-lived event stream.
    pub stream_path: String,
    /// Path of the health probe.
    pub probe_path: String,
    /// How often [`ServerConnectionPool::watch_catalog_file`] re-reads the
    /// catalog file.
    pub catalog_poll_interval: Duration,
    /// The budget of one walk over a server's addresses, from the first attempt
    /// until an address answers (Self-Hosted-Fleet.md §3.10, OQ-SF3). Default 3 s.
    pub connect_deadline: Duration,
    /// The cap on connection establishment (name resolution, TCP, TLS) at one
    /// address of a multi-address entry (OQ-SF2). It does not bound the wait for
    /// response headers, which the connect deadline bounds. Default 1000 ms.
    pub address_attempt_cap: Duration,
    /// The connect timeout of a single-address entry (no `fallback_urls`), which
    /// keeps its pre-change value: the per-address cap does not apply to it
    /// (OQ-SF2). Default 5 s.
    pub single_address_connect_timeout: Duration,
    /// How long a fallback serves before `url` is re-probed (OQ-SF1). Default 60 s.
    pub reprobe_interval: Duration,
    /// Whether a transport error is macOS Local Network privacy refusing the
    /// connection: [`macos_local_network_refusal`] in production. A test on
    /// another platform, where that refusal cannot be produced, replaces it to
    /// exercise how the pool reports one.
    pub local_network_refusal: fn(&(dyn std::error::Error + 'static)) -> bool,
}

/// The connect timeout of one address of `entry`: the per-address cap for a
/// multi-address entry, the single-address timeout otherwise (OQ-SF2).
fn connect_timeout_for(entry: &ServerEntry, config: &ServerPoolConfig) -> Duration {
    if entry.fallback_urls.is_empty() {
        config.single_address_connect_timeout
    } else {
        config.address_attempt_cap
    }
}

impl Default for ServerPoolConfig {
    fn default() -> Self {
        Self {
            backoff: BackoffPolicy::default(),
            probe_interval: Duration::from_secs(15),
            probe_timeout: Duration::from_secs(10),
            stream_idle_timeout: Duration::from_secs(45),
            stability_window: Duration::from_secs(10),
            offline_report_interval: Duration::from_secs(10 * 60),
            transport: PersistentTransport::default(),
            stream_path: DEFAULT_STREAM_PATH.to_string(),
            probe_path: DEFAULT_PROBE_PATH.to_string(),
            catalog_poll_interval: Duration::from_secs(5),
            connect_deadline: Duration::from_secs(3),
            address_attempt_cap: DEFAULT_ADDRESS_ATTEMPT_CAP,
            single_address_connect_timeout: Duration::from_secs(5),
            reprobe_interval: DEFAULT_REPROBE_INTERVAL,
            local_network_refusal: macos_local_network_refusal,
        }
    }
}

/// The server and credential one catalog entry resolves to.
#[derive(Clone)]
pub struct UpstreamTarget {
    /// The server's base URL.
    pub url: String,
    /// The credential and attribution headers to present.
    pub auth: AuthConfig,
    /// Renews `auth`'s credential after a `401` (a stored `ah login` session).
    pub renewal: Option<Arc<dyn CredentialRenewal>>,
    /// The credential is already known to be expired: renew before first use.
    pub renew_first: bool,
}

// Hand-written: `AuthConfig`'s `Debug` redacts, and the renewal stays opaque.
impl std::fmt::Debug for UpstreamTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamTarget")
            .field("url", &redact_url(&self.url))
            .field("auth", &self.auth)
            .field("renewal", &self.renewal.is_some())
            .field("renew_first", &self.renew_first)
            .finish()
    }
}

/// Resolves a catalog entry to the URL and credential to connect with.
///
/// Called once per connection generation and again after the server refused
/// the credential. The error is a sentence for the status report and the log;
/// it must never contain a credential.
pub trait UpstreamResolver: Send + Sync {
    fn resolve(&self, name: &str, entry: &ServerEntry) -> Result<UpstreamTarget, String>;
}

/// Resolves an entry from the catalog alone: its URL, its API key
/// (`api_key_file` before `api_key`) and its `user_id`. For embedders and tests
/// without the CLI's session store.
pub struct CatalogOnlyResolver;

impl UpstreamResolver for CatalogOnlyResolver {
    fn resolve(&self, _name: &str, entry: &ServerEntry) -> Result<UpstreamTarget, String> {
        let method = match entry.resolve_api_key()? {
            Some(key) => ah_rest_client::AuthMethod::api_key(key),
            None => ah_rest_client::AuthMethod::None,
        };
        Ok(UpstreamTarget {
            url: entry.url.clone(),
            auth: AuthConfig {
                method,
                user_id: entry.user_id.clone(),
                ..AuthConfig::default()
            },
            renewal: None,
            renew_first: false,
        })
    }
}

/// Told what the pool sees, synchronously. Implementations must be quick and
/// must not block: they run on the pool's tasks, under its lock, so they never
/// observe a server's events out of order with its removal.
pub trait UpstreamObserver: Send + Sync {
    /// The set of enabled servers changed (startup, reload, file change).
    fn catalog_changed(&self, _enabled: &BTreeMap<String, ServerEntry>) {}
    /// A server went online or offline.
    fn presence_changed(&self, _server: &str, _online: bool) {}
    /// The server's long-lived stream delivered an event.
    fn stream_event(&self, _server: &str, _event: &SseEvent) {}
}

/// The desktop tray's multi-server aggregator, fed by the pool's one stream
/// per server (Remote-Mode M4's roll-up, `specs/Remote-Mode.md` §3.4): each
/// tray frame a server streams is recorded, and a server that drops is shown
/// offline instead of silently keeping its last numbers.
impl UpstreamObserver for ah_rest_server::tray_metrics::MultiServerAggregator {
    fn catalog_changed(&self, enabled: &BTreeMap<String, ServerEntry>) {
        self.configure(enabled);
    }

    fn presence_changed(&self, server: &str, online: bool) {
        if !online {
            self.mark_offline(server);
        }
    }

    fn stream_event(&self, server: &str, event: &SseEvent) {
        if let Ok(frame) =
            serde_json::from_str::<ah_rest_server::tray_metrics::TrayActivity>(&event.data)
        {
            self.record_remote_frame(server, &frame);
        }
    }
}

// ---------------------------------------------------------------------------
// Status and events
// ---------------------------------------------------------------------------

/// Whether the pool currently holds a working connection to a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// Not connected yet since the server was added.
    Connecting,
    /// The stream (or, for a server without one, the probe) is healthy.
    Online,
    /// The last attempt failed or the connection dropped; a retry is pending.
    Offline,
    /// The user login this host holds for the server ended (revoked or
    /// expired), or the server accepts only a user login and the host holds
    /// none (`specs/Hub-User-Login.md` HUL-AREQ4). Nothing is sent to the
    /// server and nothing is retried until the session store changes
    /// ([`ServerConnectionPool::watch_credentials_file`]) or the daemon is
    /// asked to reconcile ([`ServerConnectionPool::credentials_changed`]).
    LoginRequired,
}

/// Why the last connection attempt failed or the last connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The resolver could not produce a URL and credential.
    Unresolved,
    /// The server could not be reached (refused, unroutable, timed out).
    Unreachable,
    /// The server refused the credential (`401`/`403` after renewal).
    Rejected,
    /// The server answered with another error status.
    ServerError,
    /// The connection failed at the HTTP protocol level.
    Protocol,
    /// The server ended the stream or the transport broke under it.
    StreamEnded,
    /// The stream went silent for longer than the idle timeout.
    Stalled,
    /// The health probe failed or timed out.
    ProbeFailed,
    /// The connect deadline ran out before any address answered
    /// (Self-Hosted-Fleet.md §3.10, "Typed outcome").
    DeadlineExhausted,
    /// Every address refused the connection before the deadline ran out.
    AllAddressesRefused,
    /// The server needs a user login this host does not hold any more
    /// ([`ConnectionState::LoginRequired`]): its login was revoked or expired
    /// (the renewal said so, [`ah_rest_client::is_user_login_ended`]), or the
    /// server refused the device credential with `403 user_login_required`.
    LoginRequired,
}

impl FailureKind {
    /// Whether this failure means the connection that was serving failed at the
    /// transport level, so the address order restarts at `url`
    /// (Self-Hosted-Fleet.md §3.10, "Stickiness and re-probe"). A server's
    /// answer (a credential refusal or another status) is not one.
    fn ends_the_connection(self) -> bool {
        matches!(
            self,
            FailureKind::Unreachable
                | FailureKind::Protocol
                | FailureKind::StreamEnded
                | FailureKind::Stalled
                | FailureKind::ProbeFailed
        )
    }
}

/// One server's connection as the pool reports it (the daemon's
/// `GetServerConnections` control RPC answers a list of these as JSON).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerConnectionStatus {
    /// The `[servers.<name>]` key.
    pub name: String,
    /// The server's base URL, without any userinfo.
    pub url: String,
    pub state: ConnectionState,
    /// HTTP version of the current (or last) connection: `HTTP/2` or
    /// `HTTP/1.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Whether the current connection carries the long-lived stream (a server
    /// that does not serve it is kept online by probes alone).
    #[serde(default)]
    pub stream: bool,
    /// RFC 3339 time the current connection came online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online_since: Option<String>,
    /// RFC 3339 time of the last stream item or successful probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    /// Round-trip time of the last successful probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_rtt_ms: Option<u64>,
    /// Failed attempts and dropped connections since the last stable
    /// connection ([`ServerPoolConfig::stability_window`]): the retry number
    /// the backoff is at. Connecting alone does not reset it; staying up for
    /// the stability window does.
    pub consecutive_failures: u32,
    /// Delay of the pending retry, while offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_ms: Option<u64>,
    /// Which of the entry's addresses serves the current connection: `0` is
    /// `url`, `n` is the `n`-th `fallback_urls` entry. An index, not an
    /// address, so it can be shown without revealing one.
    #[serde(default)]
    pub address_index: usize,
    /// How many times the server has come online since it was added.
    pub connects: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<FailureKind>,
    /// A description of the last failure. Never contains a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl ServerConnectionStatus {
    fn new(name: &str, entry: &ServerEntry) -> Self {
        Self {
            name: name.to_string(),
            url: redact_url(&entry.url),
            state: ConnectionState::Connecting,
            protocol: None,
            stream: false,
            online_since: None,
            last_seen: None,
            probe_rtt_ms: None,
            consecutive_failures: 0,
            next_retry_ms: None,
            address_index: 0,
            connects: 0,
            last_failure: None,
            last_error: None,
        }
    }
}

/// What the pool publishes to [`ServerConnectionPool::subscribe`]rs.
#[derive(Debug, Clone, PartialEq)]
pub enum PoolEvent {
    /// A server went online or offline.
    Presence { server: String, online: bool },
    /// A connection attempt to a server is starting.
    Attempt { server: String, attempt: u32 },
    /// The attempt failed (or the connection dropped); the next one runs after
    /// `delay`.
    RetryScheduled {
        server: String,
        attempt: u32,
        delay: Duration,
    },
    /// The server left the pool (removed or disabled in the catalog).
    Removed { server: String },
}

// ---------------------------------------------------------------------------
// The pool
// ---------------------------------------------------------------------------

/// The daemon's persistent upstream connection pool (see the module docs).
///
/// Cheap to clone: every clone is the same pool. Dropping the last clone stops
/// every connection.
#[derive(Clone)]
pub struct ServerConnectionPool {
    inner: Arc<PoolInner>,
}

struct PoolInner {
    config: ServerPoolConfig,
    resolver: Arc<dyn UpstreamResolver>,
    observers: RwLock<Vec<Arc<dyn UpstreamObserver>>>,
    servers: Mutex<BTreeMap<String, Slot>>,
    events: broadcast::Sender<PoolEvent>,
    next_generation: AtomicU64,
    background: Mutex<Vec<JoinHandle<()>>>,
    /// Bumped whenever the credentials a server resolves to may have changed
    /// ([`ServerConnectionPool::credentials_changed`]): what a server parked
    /// as [`ConnectionState::LoginRequired`] waits for instead of a retry
    /// timer.
    credentials_epoch: tokio::sync::watch::Sender<u64>,
}

struct Slot {
    entry: ServerEntry,
    /// Distinguishes this slot's task from a replaced one's: a task whose
    /// generation no longer matches stops instead of publishing.
    generation: u64,
    status: ServerConnectionStatus,
    /// The pooled client, present once resolved; handed out only while online.
    client: Option<RestClient>,
    task: Option<JoinHandle<()>>,
}

impl Drop for PoolInner {
    fn drop(&mut self) {
        let servers = self.servers.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in servers.values_mut() {
            if let Some(task) = slot.task.take() {
                task.abort();
            }
        }
        let background =
            self.background.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        for task in background.drain(..) {
            task.abort();
        }
    }
}

impl ServerConnectionPool {
    /// An empty pool. Nothing connects until [`Self::reconcile`].
    pub fn new(config: ServerPoolConfig, resolver: Arc<dyn UpstreamResolver>) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(PoolInner {
                config,
                resolver,
                observers: RwLock::new(Vec::new()),
                servers: Mutex::new(BTreeMap::new()),
                events,
                next_generation: AtomicU64::new(1),
                background: Mutex::new(Vec::new()),
                credentials_epoch: tokio::sync::watch::channel(0).0,
            }),
        }
    }

    /// Also tell `observer` what the pool sees. It is told the current set of
    /// enabled servers immediately.
    pub fn add_observer(&self, observer: Arc<dyn UpstreamObserver>) {
        let servers = self.inner.servers.lock().expect("server pool lock");
        let enabled: BTreeMap<String, ServerEntry> =
            servers.iter().map(|(name, slot)| (name.clone(), slot.entry.clone())).collect();
        observer.catalog_changed(&enabled);
        self.inner.observers.write().expect("observers lock").push(observer);
    }

    /// The pool's events: presence changes, attempts, scheduled retries and
    /// removals.
    pub fn subscribe(&self) -> broadcast::Receiver<PoolEvent> {
        self.inner.events.subscribe()
    }

    /// Connect to every enabled entry of `catalog` not yet connected,
    /// disconnect from every server no longer in it (or disabled), and
    /// reconnect to every server whose entry changed. Unchanged servers keep
    /// their connection.
    ///
    /// Must be called within a Tokio runtime (it spawns the connection tasks).
    pub fn reconcile(&self, catalog: &BTreeMap<String, ServerEntry>) {
        let enabled: BTreeMap<String, ServerEntry> = catalog
            .iter()
            .filter(|(_, entry)| entry.enabled)
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect();
        let mut servers = self.inner.servers.lock().expect("server pool lock");

        let stale: Vec<String> = servers
            .iter()
            .filter(|(name, slot)| enabled.get(*name) != Some(&slot.entry))
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            if let Some(mut slot) = servers.remove(&name) {
                if let Some(task) = slot.task.take() {
                    task.abort();
                }
                info!(server = %name, "upstream server left the connection pool");
                let _ = self.inner.events.send(PoolEvent::Removed {
                    server: name.clone(),
                });
            }
        }

        for (name, entry) in &enabled {
            if servers.contains_key(name) {
                continue;
            }
            let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
            let task = tokio::spawn(run_connection(
                Arc::downgrade(&self.inner),
                name.clone(),
                entry.clone(),
                generation,
                self.inner.config.clone(),
                Arc::clone(&self.inner.resolver),
            ));
            info!(server = %name, url = %redact_url(&entry.url), "upstream server joined the connection pool");
            servers.insert(
                name.clone(),
                Slot {
                    entry: entry.clone(),
                    generation,
                    status: ServerConnectionStatus::new(name, entry),
                    client: None,
                    task: Some(task),
                },
            );
        }

        for observer in self.inner.observers.read().expect("observers lock").iter() {
            observer.catalog_changed(&enabled);
        }
    }

    /// Re-read the catalog at `path` now and every
    /// [`ServerPoolConfig::catalog_poll_interval`], reconciling whenever its
    /// contents change. A missing file is an empty catalog. An unparseable
    /// file leaves the pool as it is; an invalid entry is skipped. Both are
    /// logged once per change.
    ///
    /// Must be called within a Tokio runtime.
    pub fn watch_catalog_file(&self, path: PathBuf) {
        let weak = Arc::downgrade(&self.inner);
        let interval = self.inner.config.catalog_poll_interval;
        let task = tokio::spawn(async move {
            let mut last: Option<String> = None;
            loop {
                let body = match tokio::fs::read_to_string(&path).await {
                    Ok(body) => body,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
                    Err(err) => {
                        warn!(path = %path.display(), error = %err, "cannot read the servers catalog");
                        tokio::time::sleep(interval).await;
                        continue;
                    }
                };
                if last.as_deref() != Some(body.as_str()) {
                    let Some(inner) = weak.upgrade() else { return };
                    match parse_valid_catalog(&body) {
                        Ok(valid) => ServerConnectionPool { inner }.reconcile(&valid),
                        Err(err) => {
                            warn!(path = %path.display(), error = %err, "keeping the current server connections: the servers catalog does not parse");
                        }
                    }
                    last = Some(body);
                }
                tokio::time::sleep(interval).await;
            }
        });
        self.inner.background.lock().expect("background lock").push(task);
    }

    /// The pooled client of server `name` while it is online. Every request
    /// sent through it (and its clones) shares the pool's connection to that
    /// server. Take a fresh one per operation: after a reconnect the pool may
    /// have rebuilt it.
    pub fn client(&self, name: &str) -> Option<RestClient> {
        let servers = self.inner.servers.lock().expect("server pool lock");
        servers
            .get(name)
            .filter(|slot| slot.status.state == ConnectionState::Online)
            .and_then(|slot| slot.client.clone())
    }

    /// Every server's connection status, by name.
    pub fn status(&self) -> Vec<ServerConnectionStatus> {
        let servers = self.inner.servers.lock().expect("server pool lock");
        servers.values().map(|slot| slot.status.clone()).collect()
    }

    /// One server's connection status.
    pub fn status_of(&self, name: &str) -> Option<ServerConnectionStatus> {
        let servers = self.inner.servers.lock().expect("server pool lock");
        servers.get(name).map(|slot| slot.status.clone())
    }

    /// A handle that does not keep the pool alive: the background work layered
    /// on the pool (Federated-Remote-Daemon M2's lifecycle sync and elevated
    /// streams) holds one, so dropping the last [`ServerConnectionPool`] still
    /// closes every connection.
    pub fn downgrade(&self) -> WeakServerConnectionPool {
        WeakServerConnectionPool {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// The credentials servers resolve to may have changed (a new `ah login`,
    /// an `ah logout`, a `ReconcileFleet` poke): every server parked as
    /// [`ConnectionState::LoginRequired`] resolves its credential again and
    /// reconnects (`specs/Hub-User-Login.md` HUL-AREQ4). Servers that are
    /// online or retrying are not disturbed.
    pub fn credentials_changed(&self) {
        self.inner.credentials_epoch.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    /// Watch the session store at `path` (the file `ah login` writes) and
    /// call [`Self::credentials_changed`] whenever it changes: its size or
    /// modification time, read every
    /// [`ServerPoolConfig::catalog_poll_interval`]. Only file metadata is
    /// read; a server parked as `login_required` is asked nothing until the
    /// file changes (HUL-AREQ4: "it watches the file").
    ///
    /// Must be called within a Tokio runtime.
    pub fn watch_credentials_file(&self, path: PathBuf) {
        let weak = Arc::downgrade(&self.inner);
        let interval = self.inner.config.catalog_poll_interval;
        let task = tokio::spawn(async move {
            let stamp = |path: &PathBuf| {
                std::fs::metadata(path).ok().map(|meta| (meta.len(), meta.modified().ok()))
            };
            let mut last = stamp(&path);
            loop {
                tokio::time::sleep(interval).await;
                let now = stamp(&path);
                if now != last {
                    last = now;
                    let Some(inner) = weak.upgrade() else { return };
                    debug!(path = %path.display(), "the session store changed; servers waiting for a login resolve again");
                    ServerConnectionPool { inner }.credentials_changed();
                }
            }
        });
        self.inner.background.lock().expect("background lock").push(task);
    }

    /// Stop every connection and the catalog watch. The pool stays usable: a
    /// later [`Self::reconcile`] connects again.
    pub fn shutdown(&self) {
        let mut servers = self.inner.servers.lock().expect("server pool lock");
        for (name, mut slot) in std::mem::take(&mut *servers) {
            if let Some(task) = slot.task.take() {
                task.abort();
            }
            let _ = self.inner.events.send(PoolEvent::Removed { server: name });
        }
        for task in self.inner.background.lock().expect("background lock").drain(..) {
            task.abort();
        }
    }
}

/// A [`ServerConnectionPool`] handle that does not keep it alive
/// ([`ServerConnectionPool::downgrade`]).
#[derive(Clone)]
pub struct WeakServerConnectionPool {
    inner: Weak<PoolInner>,
}

impl WeakServerConnectionPool {
    /// The pool, while any strong handle to it is left.
    pub fn upgrade(&self) -> Option<ServerConnectionPool> {
        self.inner.upgrade().map(|inner| ServerConnectionPool { inner })
    }
}

/// The entries of a `[servers.<name>]` catalog body that pass
/// [`ServerEntry::validate`]; each invalid one is logged and skipped, so one
/// bad entry does not disconnect every other server. Fails only when the body
/// does not parse.
///
/// Each valid entry's `ca_cert_file` is registered as a trust anchor for that
/// server's addresses ([`ah_rest_client::trust`]) on every read, so a CA
/// pinned by `ah login --bootstrap-token` is trusted by the pool's connections
/// from the first reconcile, and an entry edited to drop it stops trusting it.
pub fn parse_valid_catalog(body: &str) -> Result<BTreeMap<String, ServerEntry>, String> {
    let catalog = ah_config_types::server::parse_servers_catalog(body)?;
    Ok(catalog
        .into_iter()
        .filter(|(name, entry)| match entry.validate() {
            Ok(()) => {
                ah_rest_client::trust::sync_catalog_entry(
                    &entry.addresses().collect::<Vec<_>>(),
                    entry.resolved_ca_cert_file().as_deref(),
                );
                true
            }
            Err(err) => {
                warn!(server = %name, error = %err, "skipping an invalid servers catalog entry");
                false
            }
        })
        .collect())
}

impl ah_rest_server::connected_servers::ServersCatalogObserver for ServerConnectionPool {
    fn servers_catalog_changed(&self, catalog: &BTreeMap<String, ServerEntry>) {
        self.reconcile(catalog);
    }
}

// ---------------------------------------------------------------------------
// One server's connection task
// ---------------------------------------------------------------------------

/// What a task may change in its slot. Returns `false` (and changes nothing)
/// when the pool is gone or the slot was replaced, so the task stops.
fn with_slot(
    weak: &Weak<PoolInner>,
    name: &str,
    generation: u64,
    update: impl FnOnce(&mut Slot, &PoolInner),
) -> bool {
    let Some(inner) = weak.upgrade() else {
        return false;
    };
    let mut servers = inner.servers.lock().expect("server pool lock");
    match servers.get_mut(name) {
        Some(slot) if slot.generation == generation => {
            update(slot, &inner);
            true
        }
        _ => false,
    }
}

fn notify(inner: &PoolInner, each: impl Fn(&dyn UpstreamObserver)) {
    for observer in inner.observers.read().expect("observers lock").iter() {
        each(observer.as_ref());
    }
}

/// How one connection attempt or one connected period ended.
struct Ending {
    kind: FailureKind,
    message: String,
    /// The connection was probably refused by macOS Local Network privacy
    /// ([`refused_by_local_network_privacy`]).
    local_network_refused: bool,
}

impl Ending {
    fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            local_network_refused: false,
        }
    }

    /// This ending, marked as a refusal by macOS Local Network privacy: its
    /// message names the cause ([`LOCAL_NETWORK_REFUSED`]) when `refused`.
    fn refused_by_local_network(mut self, refused: bool) -> Self {
        if refused && !self.local_network_refused {
            self.message = format!("{LOCAL_NETWORK_REFUSED}: {}", self.message);
            self.local_network_refused = true;
        }
        self
    }
}

/// The transport an attempt uses for `url`: HTTP/2 negotiated over TLS, HTTP/2
/// with prior knowledge over plaintext.
fn preferred_version(url: &str) -> HttpVersionPreference {
    if url.starts_with("https://") {
        HttpVersionPreference::Negotiate
    } else {
        HttpVersionPreference::Http2PriorKnowledge
    }
}

/// The resolved target and the pooled clients built for it, kept across
/// reconnects of one generation.
///
/// Keeping them matters twice over: a reconnect reuses the client's
/// connection pool instead of discarding it, and — because every client here
/// is derived from the first one, sharing its [`CredentialRenewal`] hook and
/// the credential that hook last produced — a stored session renewed once is
/// not presented in its expired form again (which would spend a rotated refresh
/// token a second time).
#[derive(Default)]
struct ClientCache {
    target: Option<UpstreamTarget>,
    /// One client per address index and transport version. Every one shares
    /// the first client's renewal hook (see [`Self::client`]).
    clients: Vec<(usize, HttpVersionPreference, RestClient)>,
    /// Raised by these clients' renewal hook when it reports that the user
    /// login ended ([`LoginEndWatch`]); the connection then stops at once
    /// ([`supervise`]). Replaced with the clients, so a raise of a discarded
    /// client never stops the next connection.
    login_ended: Arc<LoginEndedSignal>,
}

/// Raised when a request made through the pool's client learned that the
/// user login ended (`specs/Hub-User-Login.md` HUL-AREQ4), so the connection
/// stops handing the client out after the first such request instead of
/// letting every caller find out on its own.
#[derive(Default)]
struct LoginEndedSignal {
    /// `notify_one` keeps a permit, so a raise that comes before
    /// [`supervise`] waits is not lost.
    notify: tokio::sync::Notify,
}

/// The renewal hook the pool installs around the resolved one: the same
/// renewal, which raises [`LoginEndedSignal`] when it fails because the user
/// login ended ([`ah_rest_client::is_user_login_ended`]).
struct LoginEndWatch {
    renewal: Arc<dyn CredentialRenewal>,
    signal: Arc<LoginEndedSignal>,
}

#[async_trait::async_trait]
impl CredentialRenewal for LoginEndWatch {
    async fn renew(
        &self,
        rejected: &ah_rest_client::AuthMethod,
    ) -> Result<ah_rest_client::AuthMethod, String> {
        let renewed = self.renewal.renew(rejected).await;
        if let Err(message) = &renewed {
            if ah_rest_client::is_user_login_ended(message) {
                self.signal.notify.notify_one();
            }
        }
        renewed
    }
}

impl ClientCache {
    /// Forget the target (after the server refused it, or it did not
    /// resolve), so the next attempt resolves it again.
    fn reset(&mut self) {
        self.target = None;
        self.clients.clear();
        self.login_ended = Arc::default();
    }

    /// The resolved target, resolving it when needed.
    fn target(
        &mut self,
        name: &str,
        entry: &ServerEntry,
        resolver: &Arc<dyn UpstreamResolver>,
    ) -> Result<UpstreamTarget, Ending> {
        if let Some(target) = &self.target {
            return Ok(target.clone());
        }
        let target = resolver.resolve(name, entry).map_err(|message| {
            // HUL-AREQ4: a login the store already knows has ended is not a
            // resolution failure to retry; the server waits for a new login.
            let kind = if ah_rest_client::is_user_login_ended(&message) {
                FailureKind::LoginRequired
            } else {
                FailureKind::Unresolved
            };
            Ending::new(kind, message)
        })?;
        self.target = Some(target.clone());
        Ok(target)
    }

    /// The pooled client for the address at `index` (`address`), speaking
    /// `version`.
    fn client(
        &mut self,
        target: &UpstreamTarget,
        address: &str,
        index: usize,
        connect_timeout: Duration,
        config: &ServerPoolConfig,
        version: HttpVersionPreference,
    ) -> Result<RestClient, Ending> {
        if let Some((_, _, client)) =
            self.clients.iter().find(|(i, v, _)| *i == index && *v == version)
        {
            return Ok(client.clone());
        }
        // The connect timeout is this client's (OQ-SF2): it bounds connection
        // establishment for this address and nothing after it.
        let transport = PersistentTransport {
            version,
            connect_timeout,
            ..config.transport.clone()
        };
        // Derive from an existing client when there is one: the clone shares
        // its renewal hook and renewed credential, and only its address changes.
        let unresolved =
            |err: RestClientError| Ending::new(FailureKind::Unresolved, describe_error(&err));
        let base = match self.clients.first() {
            Some((_, _, client)) => client.with_base_url(address).map_err(unresolved)?,
            None => {
                let client =
                    RestClient::from_url(address, target.auth.clone()).map_err(unresolved)?;
                match target.renewal.clone() {
                    Some(renewal) => client.with_credential_renewal_due(
                        Arc::new(LoginEndWatch {
                            renewal,
                            signal: Arc::clone(&self.login_ended),
                        }),
                        target.renew_first,
                    ),
                    None => client,
                }
            }
        };
        let client = base.with_persistent_transport(&transport).map_err(unresolved)?;
        self.clients.push((index, version, client.clone()));
        Ok(client)
    }
}

/// The failure streak a server's connection is in, from its first failed
/// attempt to the connection that ends it: what the pool logs about it
/// (`specs/Auto-Daemonization.md` § AHR streaming upstream, "Logged events").
#[derive(Default)]
struct Outage {
    /// When the first attempt of the streak failed; `None` outside a streak.
    since: Option<std::time::Instant>,
    /// The failed attempts and dropped connections of the streak.
    failures: u32,
    /// Whether the streak's local-network refusal has been reported
    /// ([`LOCAL_NETWORK_REFUSED_REMEDY`]): once per outage.
    local_network_alerted: bool,
    /// When the streak was last reported at WARN; the next WARN comes
    /// [`ServerPoolConfig::offline_report_interval`] later.
    last_warned: Option<std::time::Instant>,
}

impl Outage {
    fn failed(&mut self) {
        self.since.get_or_insert_with(std::time::Instant::now);
        self.failures = self.failures.saturating_add(1);
    }

    fn duration_ms(&self) -> u64 {
        self.since.map_or(0, |since| since.elapsed().as_millis() as u64)
    }
}

/// What one server's connection loop carries from attempt to attempt.
struct AttemptState {
    /// Resolved once per generation, and again after the server refused it.
    clients: ClientCache,
    /// The failure streak the connection is in, if any.
    outage: Outage,
    /// Which address serves, and the re-probe clock of a fallback
    /// (Self-Hosted-Fleet.md §3.10). Kept across attempts.
    selector: AddressSelector,
}

impl AttemptState {
    fn new(entry: &ServerEntry, config: &ServerPoolConfig) -> Self {
        Self {
            clients: ClientCache::default(),
            outage: Outage::default(),
            selector: AddressSelector::new(entry).with_reprobe_interval(config.reprobe_interval),
        }
    }
}

/// How one connected period ended ([`supervise`]).
enum Ended {
    /// The connection failed or ended.
    Failed(Ending),
    /// While a fallback served, `url` answered its re-probe: reconnect there.
    /// Not a failure, so the backoff is untouched.
    Reprobe,
}

/// The re-probe a connection carries while a fallback serves: the primary
/// address's client, and the selector whose clock it reports to.
struct FallbackReprobe<'a> {
    primary: RestClient,
    selector: &'a mut AddressSelector,
}

async fn run_connection(
    weak: Weak<PoolInner>,
    name: String,
    entry: ServerEntry,
    generation: u64,
    config: ServerPoolConfig,
    resolver: Arc<dyn UpstreamResolver>,
) {
    let mut jitter = Jitter::seeded(&name, generation);
    let mut failures: u32 = 0;
    let mut state = AttemptState::new(&entry, &config);
    loop {
        let attempt = failures.saturating_add(1);
        // Taken before the attempt, so a credential change made while it runs
        // is not missed by a login wait after it.
        let Some(mut credentials) = weak.upgrade().map(|inner| inner.credentials_epoch.subscribe())
        else {
            return;
        };
        let alive = with_slot(&weak, &name, generation, |_, inner| {
            let _ = inner.events.send(PoolEvent::Attempt {
                server: name.clone(),
                attempt,
            });
        });
        if !alive {
            return;
        }

        let (ended, stable) = match connect_and_serve(
            &weak, &name, &entry, generation, &config, &resolver, &mut state,
        )
        .await
        {
            Some(outcome) => outcome,
            // The slot is gone.
            None => return,
        };
        let ending = match ended {
            Ended::Failed(ending) => ending,
            // The primary is back: reconnect at once, under the same backoff.
            Ended::Reprobe => continue,
        };
        if stable {
            // A connection that stayed up for the stability window resets the
            // count: the first retry after its drop waits the initial delay.
            // A connection that dropped sooner does not, so a server that
            // accepts and closes at once keeps backing off up to the cap.
            failures = 0;
        }
        if matches!(
            ending.kind,
            FailureKind::Rejected | FailureKind::Unresolved | FailureKind::LoginRequired
        ) {
            state.clients.reset();
        }
        if ending.kind == FailureKind::LoginRequired {
            // HUL-AREQ4: no retry loop and no backoff schedule. The server is
            // parked, logged once, and asked nothing until the credentials
            // change.
            if !park_for_login(&weak, &name, generation, &ending, &mut credentials).await {
                return;
            }
            continue;
        }
        if ending.kind.ends_the_connection() {
            // The address that was serving failed: the next connect tries `url` first.
            state.selector.connection_lost();
        }

        failures = failures.saturating_add(1);
        let delay = config.backoff.delay(failures, jitter.next_unit());
        state.outage.failed();
        // The server's own error text may quote what it was sent; the log and
        // the status (`last_error`) carry only the scrubbed text (FOBS-AREQ4).
        let error = ah_rest_api_contract::redaction::redact_secrets(&ending.message);
        // A server that stays unreachable is reported again at WARN on a fixed
        // period, with the outage so far (specs/Fleet-Observability.md
        // FOBS-AREQ14); the failures in between stay DEBUG.
        let report_again = state
            .outage
            .last_warned
            .is_some_and(|at| at.elapsed() >= config.offline_report_interval);
        let outage_ms = state.outage.duration_ms();
        if ending.local_network_refused && !state.outage.local_network_alerted {
            // Not a WARN among the streak's DEBUG repeats: retrying cannot end
            // this outage, only an operator can (specs/Live-Upgrades.md).
            state.outage.local_network_alerted = true;
            error!(
                event = "upstream_server_local_network_refused",
                server = %name,
                error = %error,
                "{LOCAL_NETWORK_REFUSED_REMEDY}"
            );
        }
        let alive = with_slot(&weak, &name, generation, |slot, inner| {
            let was = slot.status.state;
            slot.status.state = ConnectionState::Offline;
            slot.status.consecutive_failures = failures;
            slot.status.next_retry_ms = Some(delay.as_millis() as u64);
            slot.status.last_failure = Some(ending.kind);
            slot.status.last_error = Some(error.clone());
            slot.status.online_since = None;
            if was != ConnectionState::Offline {
                // The streak's first WARN; its repeats are DEBUG, but for the
                // periodic WARN below, and the connection that ends it reports
                // it (`upstream_server_online`, `recovered=true`).
                warn!(
                    event = "upstream_server_reconnect_failed",
                    server = %name,
                    failures = state.outage.failures,
                    failure = ?ending.kind,
                    error = %error,
                    "upstream server offline; retrying (repeats are DEBUG, with a WARN every 10 minutes while it stays offline)"
                );
                let _ = inner.events.send(PoolEvent::Presence {
                    server: name.clone(),
                    online: false,
                });
                notify(inner, |observer| observer.presence_changed(&name, false));
            } else if report_again {
                warn!(
                    event = "upstream_server_reconnect_failed",
                    server = %name,
                    failures = state.outage.failures,
                    outage_ms,
                    failure = ?ending.kind,
                    error = %error,
                    "upstream server still offline; retrying"
                );
            } else {
                debug!(
                    event = "upstream_server_reconnect_failed",
                    server = %name,
                    failures = state.outage.failures,
                    failure = ?ending.kind,
                    error = %error,
                    "upstream reconnect failed"
                );
            }
            let _ = inner.events.send(PoolEvent::RetryScheduled {
                server: name.clone(),
                attempt: failures,
                delay,
            });
        });
        // The streak's first failure, which logs its WARN, and each periodic
        // repeat restart the clock.
        if state.outage.last_warned.is_none() || report_again {
            state.outage.last_warned = Some(std::time::Instant::now());
        }
        if !alive {
            return;
        }
        tokio::time::sleep(delay).await;
    }
}

/// Park server `name` as [`ConnectionState::LoginRequired`] after `ending`,
/// then wait until the credentials change ([`PoolInner::credentials_epoch`]).
/// The state change is logged once: a server that resolves again and is still
/// without a login stays parked silently. Returns `false` when the pool or
/// the slot is gone.
async fn park_for_login(
    weak: &Weak<PoolInner>,
    name: &str,
    generation: u64,
    ending: &Ending,
    credentials: &mut tokio::sync::watch::Receiver<u64>,
) -> bool {
    let error = ah_rest_api_contract::redaction::redact_secrets(&ending.message);
    let alive = with_slot(weak, name, generation, |slot, inner| {
        let was = slot.status.state;
        slot.status.state = ConnectionState::LoginRequired;
        slot.status.next_retry_ms = None;
        slot.status.online_since = None;
        slot.status.last_failure = Some(FailureKind::LoginRequired);
        slot.status.last_error = Some(error.clone());
        // Nothing may be sent with the dead credential, by any caller.
        slot.client = None;
        if was == ConnectionState::LoginRequired {
            return;
        }
        warn!(
            event = "upstream_server_login_required",
            server = %name,
            error = %error,
            "upstream server needs a user login; nothing is sent to it until `ah login` stores one"
        );
        if was == ConnectionState::Online {
            let _ = inner.events.send(PoolEvent::Presence {
                server: name.to_string(),
                online: false,
            });
            notify(inner, |observer| observer.presence_changed(name, false));
        }
    });
    if !alive {
        return false;
    }
    // Holds no strong handle to the pool: dropping the pool drops the
    // sender, which ends the wait.
    credentials.changed().await.is_ok()
}

/// A connection the walk opened: the address that answered, the client that
/// reached it, the stream it carries (`None` for a server that does not serve
/// one), and the transport version that worked.
struct Opened {
    index: usize,
    client: RestClient,
    stream: Option<EventStream>,
    version: HttpVersionPreference,
}

/// Whether `err` is a transport refusal: the address could not be connected,
/// or its connection attempt timed out (Self-Hosted-Fleet.md §3.10).
fn is_refusal(err: &RestClientError) -> bool {
    matches!(err, RestClientError::Http(http) if http.is_connect() || http.is_timeout())
}

/// Walk the entry's addresses in the selector's order until one answers, and
/// open the event stream there (Self-Hosted-Fleet.md §3.10, "Order and
/// attempts"). Each address's connection is capped by the per-address cap, which
/// is the client's connect timeout (see [`ClientCache::client`]). Once connected,
/// an attempt may wait for response headers until the connect deadline runs out,
/// and that is [`FailureKind::DeadlineExhausted`], not a connect failure. A
/// transport refusal, or a `421`, moves on to the next address. Any other response is the server's answer and ends
/// the walk, and so does a credential refusal: a `401` or `403` is never retried
/// through another address. Returns `Ok(None)` when the slot is gone.
async fn open_address(
    weak: &Weak<PoolInner>,
    name: &str,
    entry: &ServerEntry,
    target: &UpstreamTarget,
    generation: u64,
    config: &ServerPoolConfig,
    state: &mut AttemptState,
) -> Result<Option<Opened>, Ending> {
    let mut version = preferred_version(&entry.url);
    let started = std::time::Instant::now();
    let deadline = started + config.connect_deadline;
    let deadline_exhausted = || {
        Ending::new(
            FailureKind::DeadlineExhausted,
            format!(
                "no address answered within the {} ms connect deadline",
                config.connect_deadline.as_millis()
            ),
        )
    };
    let mut run = state.selector.begin(deadline, started);
    // Set when the same address must be tried again over another transport.
    let mut retry: Option<(usize, String)> = None;
    let mut last_refusal = String::from("no address was tried");
    // Whether an address's refusal was macOS Local Network privacy's: the
    // walk's ending then says so, whichever way it ends.
    let mut local_network_refused = false;
    loop {
        let (index, address) = match retry.take() {
            Some((index, address)) => (index, address),
            None => match run.next(std::time::Instant::now()) {
                Ok((index, address, _)) => (index, address),
                Err(AddressFailure::DeadlineExhausted) => {
                    return Err(
                        deadline_exhausted().refused_by_local_network(local_network_refused)
                    );
                }
                Err(AddressFailure::AllAddressesRefused) => {
                    return Err(Ending::new(
                        FailureKind::AllAddressesRefused,
                        format!("every address refused the connection: {last_refusal}"),
                    )
                    .refused_by_local_network(local_network_refused));
                }
            },
        };
        let connect_timeout = connect_timeout_for(entry, config);
        let client =
            state
                .clients
                .client(target, &address, index, connect_timeout, config, version)?;
        // Publish the client before the attempt, so the slot's client and the
        // connection being opened are the same pool.
        if !with_slot(weak, name, generation, |slot, _| {
            slot.client = Some(client.clone())
        }) {
            return Ok(None);
        }
        // The wait for response headers is bounded by what the deadline has
        // left, never by the connect cap: the cap has already bounded the
        // connection, and an address that accepted it has the rest of the
        // deadline to answer.
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        if wait.is_zero() {
            return Err(deadline_exhausted().refused_by_local_network(local_network_refused));
        }
        let answer = match tokio::time::timeout(wait, client.open_event_stream(&config.stream_path))
            .await
        {
            Ok(answer) => answer,
            // No response headers before the deadline: the walk is out of
            // budget, which is not a connect failure.
            Err(_elapsed) => {
                return Err(deadline_exhausted().refused_by_local_network(local_network_refused));
            }
        };
        match answer {
            Ok(stream) => {
                run.answered(index, std::time::Instant::now());
                return Ok(Some(Opened {
                    index,
                    client,
                    stream: Some(stream),
                    version,
                }));
            }
            // A server that does not serve the stream is kept by probes alone.
            Err(RestClientError::ServerError { status, .. })
                if matches!(status.as_u16(), 404 | 405 | 501) =>
            {
                run.answered(index, std::time::Instant::now());
                return Ok(Some(Opened {
                    index,
                    client,
                    stream: None,
                    version,
                }));
            }
            Err(RestClientError::ServerError { status, .. }) if status.as_u16() == 421 => {
                last_refusal = "an address answered 421 Misdirected Request".to_string();
                run.refused(index);
            }
            Err(err) if is_refusal(&err) => {
                local_network_refused |= transport_refused_by_local_network(&err, config);
                last_refusal = describe_error(&err);
                run.refused(index);
            }
            Err(err) => {
                if version == HttpVersionPreference::Http2PriorKnowledge
                    && is_protocol_mismatch(&err)
                {
                    debug!(server = %name, "server does not speak HTTP/2 with prior knowledge; retrying over HTTP/1.1");
                    version = HttpVersionPreference::Http1Only;
                    retry = Some((index, address));
                    continue;
                }
                // Any other HTTP response is the server's answer: that address
                // serves, and the walk ends with its error.
                if matches!(err, RestClientError::ServerError { .. }) {
                    run.answered(index, std::time::Instant::now());
                }
                return Err(classify(&err, config).refused_by_local_network(local_network_refused));
            }
        }
    }
}

/// One attempt: walk the entry's addresses until one answers
/// ([`open_address`]), then keep that connection online. While a fallback
/// serves, the connection carries the re-probe of `url`. Returns how it ended
/// and whether the connection proved stable ([`ServerPoolConfig::stability_window`])
/// before it did, or `None` when the slot is gone.
async fn connect_and_serve(
    weak: &Weak<PoolInner>,
    name: &str,
    entry: &ServerEntry,
    generation: u64,
    config: &ServerPoolConfig,
    resolver: &Arc<dyn UpstreamResolver>,
    state: &mut AttemptState,
) -> Option<(Ended, bool)> {
    let resolved = match state.clients.target(name, entry, resolver) {
        Ok(resolved) => resolved,
        Err(ending) => return Some((Ended::Failed(ending), false)),
    };
    let opened = match open_address(weak, name, entry, &resolved, generation, config, state).await {
        Ok(Some(opened)) => opened,
        Ok(None) => return None,
        Err(ending) => return Some((Ended::Failed(ending), false)),
    };
    let Opened {
        index,
        client,
        stream,
        version,
    } = opened;
    // A server without a stream is kept online by probes alone, so the first
    // probe is its proof of life.
    if stream.is_none() {
        if let Err(ending) = probe(&client, config).await {
            return Some((Ended::Failed(ending), false));
        }
    }

    let protocol = match &stream {
        Some(stream) => stream.protocol_label().to_string(),
        None => match version {
            HttpVersionPreference::Http1Only => "HTTP/1.1".to_string(),
            HttpVersionPreference::Http2PriorKnowledge => "HTTP/2".to_string(),
            HttpVersionPreference::Negotiate => "negotiated".to_string(),
        },
    };
    let has_stream = stream.is_some();
    let fallback = index != 0;
    // The primary's client for the re-probe, built before the server is marked
    // online so that a failure here leaves the slot as it was.
    let primary = if fallback {
        let connect_timeout = connect_timeout_for(entry, config);
        match state.clients.client(&resolved, &entry.url, 0, connect_timeout, config, version) {
            Ok(primary) => Some(primary),
            Err(ending) => return Some((Ended::Failed(ending), false)),
        }
    } else {
        None
    };
    let now = chrono::Utc::now().to_rfc3339();
    let alive = with_slot(weak, name, generation, |slot, inner| {
        let was = slot.status.state;
        let previous = slot.status.address_index;
        slot.status.state = ConnectionState::Online;
        slot.status.protocol = Some(protocol.clone());
        slot.status.stream = has_stream;
        slot.status.online_since = Some(now.clone());
        slot.status.last_seen = Some(now.clone());
        slot.status.address_index = index;
        // `consecutive_failures` is left as it is: only a stable connection
        // resets it (see `supervise`).
        slot.status.next_retry_ms = None;
        if was == ConnectionState::Online {
            // A re-probe moved the connection to another address of a server
            // that stayed online: no presence change, no new connect.
            if previous != index {
                info!(
                    event = "upstream_server_address_changed",
                    server = %name,
                    fallback,
                    "upstream server now served from another of its addresses"
                );
            }
            return;
        }
        slot.status.connects += 1;
        info!(
            event = "upstream_server_online",
            server = %name,
            protocol = %protocol,
            stream = has_stream,
            fallback,
            recovered = state.outage.since.is_some(),
            outage_ms = state.outage.duration_ms(),
            failures = state.outage.failures,
            "upstream server online"
        );
        let _ = inner.events.send(PoolEvent::Presence {
            server: name.to_string(),
            online: true,
        });
        notify(inner, |observer| observer.presence_changed(name, true));
    });
    if !alive {
        return None;
    }
    // The streak, if any, ended with this connection.
    state.outage = Outage::default();

    let login_ended = Arc::clone(&state.clients.login_ended);
    let reprobe = primary.map(|primary| FallbackReprobe {
        primary,
        selector: &mut state.selector,
    });
    Some(
        supervise(
            weak,
            name,
            generation,
            config,
            &client,
            stream,
            reprobe,
            &login_ended,
        )
        .await,
    )
}

/// Keep a connected server online until its stream fails, goes silent, or a
/// probe fails. Returns how it ended and whether the connection became stable
/// first: a stream event or a successful probe at least
/// [`ServerPoolConfig::stability_window`] after it came online. Becoming
/// stable resets the slot's reported failure count at once.
///
/// While `reprobe` is set (a fallback serves), `url` is probed when the
/// selector's re-probe clock falls due. A healthy `url` ends the connection with
/// [`Ended::Reprobe`]; a failed probe leaves the fallback serving and restarts
/// the clock.
#[allow(clippy::too_many_arguments)]
async fn supervise(
    weak: &Weak<PoolInner>,
    name: &str,
    generation: u64,
    config: &ServerPoolConfig,
    client: &RestClient,
    mut stream: Option<EventStream>,
    mut reprobe: Option<FallbackReprobe<'_>>,
    login_ended: &LoginEndedSignal,
) -> (Ended, bool) {
    let connected_at = tokio::time::Instant::now();
    let mut stable = false;
    // Record a sign of health; the first one past the window makes the
    // connection stable.
    let healthy = |stable: &mut bool| {
        if !*stable && connected_at.elapsed() >= config.stability_window {
            *stable = true;
            debug!(server = %name, "upstream connection stable; backoff reset");
            with_slot(weak, name, generation, |slot, _| {
                slot.status.consecutive_failures = 0;
            });
        }
    };
    let mut probes = tokio::time::interval_at(
        tokio::time::Instant::now() + config.probe_interval,
        config.probe_interval,
    );
    probes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let idle = tokio::time::sleep(config.stream_idle_timeout);
    tokio::pin!(idle);

    loop {
        // Present only while a fallback serves: the time `url` is next re-probed.
        let reprobe_at = reprobe
            .as_ref()
            .and_then(|fallback| fallback.selector.next_reprobe())
            .map(tokio::time::Instant::from_std);
        tokio::select! {
            // A request through this connection's client learned that the
            // user login ended (HUL-AREQ4): stop handing the client out.
            () = login_ended.notify.notified() => {
                return (
                    Ended::Failed(Ending::new(
                        FailureKind::LoginRequired,
                        ah_rest_client::user_login_ended_message(name),
                    )),
                    stable,
                );
            }
            item = next_item(&mut stream) => {
                idle.as_mut().reset(tokio::time::Instant::now() + config.stream_idle_timeout);
                let now = chrono::Utc::now().to_rfc3339();
                let ending = match item {
                    Some(Ok(SseItem::Event(event))) => {
                        let alive = with_slot(weak, name, generation, |slot, inner| {
                            slot.status.last_seen = Some(now);
                            notify(inner, |observer| observer.stream_event(name, &event));
                        });
                        if !alive {
                            return (Ended::Failed(Ending::new(FailureKind::StreamEnded, "removed")), stable);
                        }
                        healthy(&mut stable);
                        None
                    }
                    Some(Ok(SseItem::Comment(_))) => {
                        with_slot(weak, name, generation, |slot, _| slot.status.last_seen = Some(now));
                        None
                    }
                    Some(Err(err)) => Some(Ending::new(FailureKind::StreamEnded, describe_error(&err))),
                    None => Some(Ending::new(FailureKind::StreamEnded, "the server ended the stream")),
                };
                if let Some(ending) = ending {
                    return (Ended::Failed(ending), stable);
                }
            }
            _ = &mut idle, if stream.is_some() => {
                return (
                    Ended::Failed(Ending::new(
                        FailureKind::Stalled,
                        format!("no stream data for {} ms", config.stream_idle_timeout.as_millis()),
                    )),
                    stable,
                );
            }
            _ = probes.tick() => {
                match probe(client, config).await {
                    Ok(rtt) => {
                        let now = chrono::Utc::now().to_rfc3339();
                        with_slot(weak, name, generation, |slot, _| {
                            slot.status.last_seen = Some(now);
                            slot.status.probe_rtt_ms = Some(rtt.as_millis() as u64);
                        });
                        healthy(&mut stable);
                    }
                    Err(ending) => return (Ended::Failed(ending), stable),
                }
            }
            _ = tokio::time::sleep_until(reprobe_at.unwrap_or_else(tokio::time::Instant::now)),
                if reprobe_at.is_some() =>
            {
                if let Some(fallback) = reprobe.as_mut() {
                    // The probe's connect is capped by the primary client's connect
                    // timeout, and its answer is bounded by the probe timeout.
                    if probe(&fallback.primary, config).await.is_ok() {
                        return (Ended::Reprobe, stable);
                    }
                    debug!(server = %name, "re-probe of the primary address failed; the fallback keeps serving");
                    fallback.selector.reprobe_failed(std::time::Instant::now());
                }
            }
        }
    }
}

/// The next stream item, or never when there is no stream (so `select!` waits
/// on the probes alone).
async fn next_item(
    stream: &mut Option<EventStream>,
) -> Option<ah_rest_client::RestClientResult<SseItem>> {
    match stream {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

/// One health probe; returns its round-trip time.
async fn probe(client: &RestClient, config: &ServerPoolConfig) -> Result<Duration, Ending> {
    let started = tokio::time::Instant::now();
    match tokio::time::timeout(
        config.probe_timeout,
        client.get_json::<serde_json::Value>(&config.probe_path),
    )
    .await
    {
        Ok(Ok(_)) => Ok(started.elapsed()),
        Ok(Err(err)) => {
            // The probe's own kind, with the cause the error carries.
            let mut ending = classify(&err, config);
            ending.kind = FailureKind::ProbeFailed;
            Err(ending)
        }
        Err(_) => Err(Ending::new(
            FailureKind::ProbeFailed,
            format!(
                "health probe timed out after {} ms",
                config.probe_timeout.as_millis()
            ),
        )),
    }
}

/// Whether `err` is what an HTTP/2-with-prior-knowledge attempt gets from a
/// server that speaks only HTTP/1.1: the TCP connection was made but the
/// exchange failed below the HTTP status level.
fn is_protocol_mismatch(err: &RestClientError) -> bool {
    match err {
        RestClientError::Http(err) => {
            !err.is_connect() && !err.is_timeout() && err.status().is_none()
        }
        _ => false,
    }
}

fn classify(err: &RestClientError, config: &ServerPoolConfig) -> Ending {
    let kind = match err {
        RestClientError::Http(http) if http.is_connect() || http.is_timeout() => {
            FailureKind::Unreachable
        }
        RestClientError::Http(_) => FailureKind::Protocol,
        RestClientError::Auth(message) if ah_rest_client::is_user_login_ended(message) => {
            FailureKind::LoginRequired
        }
        RestClientError::Auth(_) => FailureKind::Rejected,
        // HUL-AREQ1: a hub that accepts only user logins refuses the device
        // credential this host connected with; retrying cannot change that.
        RestClientError::ServerError { status, details }
            if status.as_u16() == 403 && details.detail.contains(USER_LOGIN_REQUIRED_CODE) =>
        {
            FailureKind::LoginRequired
        }
        RestClientError::ServerError { status, .. } if matches!(status.as_u16(), 401 | 403) => {
            FailureKind::Rejected
        }
        RestClientError::ServerError { .. } | RestClientError::RateLimited(_) => {
            FailureKind::ServerError
        }
        RestClientError::Timeout => FailureKind::Unreachable,
        _ => FailureKind::Protocol,
    };
    Ending::new(kind, describe_error(err))
        .refused_by_local_network(transport_refused_by_local_network(err, config))
}

/// Whether `err` is a transport error the config's check
/// ([`ServerPoolConfig::local_network_refusal`]) reads as a Local Network refusal.
fn transport_refused_by_local_network(err: &RestClientError, config: &ServerPoolConfig) -> bool {
    match err {
        RestClientError::Http(http) => (config.local_network_refusal)(http),
        _ => false,
    }
}

/// The production [`ServerPoolConfig::local_network_refusal`]: the macOS check
/// on macOS, never elsewhere.
pub fn macos_local_network_refusal(err: &(dyn std::error::Error + 'static)) -> bool {
    refused_by_local_network_privacy(err, cfg!(target_os = "macos"))
}

/// The cause a failure names when [`refused_by_local_network_privacy`] holds,
/// in front of the transport error (so `last_error` in the server list says it).
const LOCAL_NETWORK_REFUSED: &str =
    "probably refused by macOS Local Network privacy (no route to a reachable host)";

/// What the pool logs, once per outage, when a connection was refused that way.
const LOCAL_NETWORK_REFUSED_REMEDY: &str = "macOS refuses this daemon access to the \
     local network, and retrying cannot end it: macOS charges a daemon's access to the \
     process that started it, a daemon handed over from an SSH session loses it when that \
     session ends, and a background daemon cannot ask for it. Run the hand-over again \
     (`ah server activate-installed-version`; `home-switch` on a Home Manager host) from \
     a terminal window in the Mac's GUI session (specs/Live-Upgrades.md, \"macOS Local \
     Network access\")";

/// Whether a transport error is how macOS Local Network privacy refuses a
/// process: its connect fails with `EHOSTUNREACH` ("No route to host") although
/// the route exists, the kernel's network policy (NECP) having denied the flow.
/// Only on macOS (`macos`); elsewhere the error means what it says. A genuinely
/// unroutable host on a Mac reads the same, so the message says "probably".
fn refused_by_local_network_privacy(err: &(dyn std::error::Error + 'static), macos: bool) -> bool {
    if !macos {
        return false;
    }
    let mut cause = Some(err);
    while let Some(error) = cause {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::HostUnreachable)
        {
            return true;
        }
        cause = error.source();
    }
    false
}

/// A description of `err` that never carries a URL (which could hold
/// userinfo) or a header: transport errors are rendered from their source
/// chain, server errors from their status and title. A renewal's own message
/// is a user-facing sentence that never contains a credential
/// ([`CredentialRenewal`]). The result is scrubbed of credentials either
/// way: a server's title or an error's cause may quote one
/// (specs/Fleet-Observability.md FOBS-AREQ4).
pub(crate) fn describe_error(err: &RestClientError) -> String {
    ah_rest_api_contract::redaction::redact_secrets(&describe_error_unscrubbed(err))
}

fn describe_error_unscrubbed(err: &RestClientError) -> String {
    match err {
        RestClientError::Http(http) => {
            let what = if http.is_connect() {
                "connection failed"
            } else if http.is_timeout() {
                "timed out"
            } else if http.is_body() || http.is_decode() {
                "response body failed"
            } else {
                "request failed"
            };
            let mut causes = Vec::new();
            let mut source = std::error::Error::source(http);
            while let Some(cause) = source {
                causes.push(cause.to_string());
                source = cause.source();
            }
            if causes.is_empty() {
                what.to_string()
            } else {
                format!("{what}: {}", causes.join(": "))
            }
        }
        RestClientError::ServerError { status, details } => {
            format!("server answered {status}: {}", details.title)
        }
        RestClientError::Url(_) => "invalid server URL".to_string(),
        other => other.to_string(),
    }
}

/// `url` without userinfo, query or fragment (either may carry a token).
/// Anything that is not an `http`/`https` URL with a host — an unparseable
/// one, or `user:secret@host`, which parses with `user` as an opaque scheme —
/// loses its query and fragment and keeps only what follows its last `@`, so
/// a credential embedded in it is never echoed.
fn redact_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed)
            if matches!(parsed.scheme(), "http" | "https") && !parsed.cannot_be_a_base() =>
        {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string().trim_end_matches('/').to_string()
        }
        _ => {
            let bare = url.split(['?', '#']).next().unwrap_or_default();
            match bare.rsplit_once('@') {
                Some((_, rest)) => format!("[REDACTED]@{rest}"),
                None => bare.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server's title that quotes a credential is described scrubbed, for
    /// every caller of `describe_error` (lifecycle sync, routing, adaptive
    /// streams; specs/Fleet-Observability.md FOBS-AREQ4).
    #[test]
    fn a_server_title_quoting_a_token_is_described_scrubbed() {
        let error = RestClientError::ServerError {
            status: reqwest::StatusCode::FORBIDDEN,
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "token ahps_canary-0123456789 is not allowed here".to_string(),
                status: Some(403),
                detail: String::new(),
                errors: Default::default(),
            }),
        };
        let described = describe_error(&error);
        assert!(described.starts_with("server answered 403"), "{described}");
        assert!(described.ends_with(" is not allowed here"), "{described}");
        assert!(!described.contains("ahps_"), "{described}");
    }

    /// A transport error over an I/O cause, as hyper wraps a failed connect.
    /// Hand-built because the refusal it stands for (macOS NECP denying a
    /// flow) cannot be produced on a Linux test host, and `reqwest::Error`
    /// has no public constructor; the chain walk is what is under test.
    #[derive(Debug)]
    struct ConnectFailed(std::io::Error);

    impl std::fmt::Display for ConnectFailed {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("client error (Connect)")
        }
    }

    impl std::error::Error for ConnectFailed {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    /// The 2026-11-05 m3 outage: after a hand-over over SSH, every connect of
    /// the new daemon failed with `EHOSTUNREACH` ("reason: NECP" in the
    /// kernel log) while the hub answered from a shell. On macOS that cause,
    /// anywhere in the chain, reads as a Local Network refusal; elsewhere, or
    /// for another cause, it does not.
    #[test]
    fn a_no_route_connect_failure_on_macos_reads_as_a_local_network_refusal() {
        let no_route = ConnectFailed(std::io::Error::from(std::io::ErrorKind::HostUnreachable));
        let refused = ConnectFailed(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        let broken_pipe = ConnectFailed(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        assert!(refused_by_local_network_privacy(&no_route, true));
        assert!(
            refused_by_local_network_privacy(&no_route.0, true),
            "the I/O error itself counts too"
        );
        assert!(
            !refused_by_local_network_privacy(&no_route, false),
            "only on macOS"
        );
        assert!(!refused_by_local_network_privacy(&refused, true));
        assert!(
            !refused_by_local_network_privacy(&broken_pipe, true),
            "the cut of an open flow is not the evidence; the refused reconnect is"
        );
        assert!(
            LOCAL_NETWORK_REFUSED_REMEDY.contains("terminal window in the Mac's GUI session"),
            "the alert names the remedy"
        );
    }

    #[test]
    fn backoff_doubles_from_initial_up_to_the_cap() {
        let policy = BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(1000),
            jitter: 0.0,
        };
        let delays: Vec<u128> = (1..=6).map(|n| policy.delay(n, 0.5).as_millis()).collect();
        assert_eq!(delays, vec![100, 200, 400, 800, 1000, 1000]);
        assert_eq!(policy.base_delay(u32::MAX), Duration::from_millis(1000));
    }

    #[test]
    fn jitter_stays_within_its_bounds_and_under_the_cap() {
        let policy = BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(1000),
            jitter: 0.25,
        };
        let mut jitter = Jitter::seeded("hub", 1);
        for attempt in 1..=8 {
            let (low, high) = policy.bounds(attempt);
            for _ in 0..200 {
                let delay = policy.delay(attempt, jitter.next_unit());
                assert!(
                    delay >= low && delay <= high,
                    "{attempt}: {delay:?} not in {low:?}..={high:?}"
                );
                assert!(delay <= policy.max);
            }
        }
        assert_eq!(policy.delay(1, 0.0), Duration::from_millis(75));
        assert_eq!(policy.delay(1, 1.0), Duration::from_millis(125));
    }

    #[test]
    fn jitter_samples_cover_the_unit_interval() {
        let mut jitter = Jitter::seeded("hub", 7);
        let samples: Vec<f64> = (0..1000).map(|_| jitter.next_unit()).collect();
        assert!(samples.iter().all(|s| (0.0..1.0).contains(s)));
        assert!(samples.iter().any(|s| *s < 0.1));
        assert!(samples.iter().any(|s| *s > 0.9));
    }

    #[test]
    fn urls_are_reported_without_userinfo() {
        assert_eq!(
            redact_url("https://user:secret@hub.invalid:8443/base/"),
            "https://hub.invalid:8443/base"
        );
        assert_eq!(redact_url("http://127.0.0.1:3001"), "http://127.0.0.1:3001");
        // Anything but an http(s) URL with a host keeps only what follows its
        // last `@`: the userinfo before it is the credential, never the part
        // to echo.
        assert_eq!(redact_url("not a url user:secret@x"), "[REDACTED]@x");
        assert_eq!(redact_url("user:secret@hub.local"), "[REDACTED]@hub.local");
        assert_eq!(redact_url("hub.local:8443"), "hub.local:8443");
        assert_eq!(redact_url("not a url?token=ahpx_secret"), "not a url");
        assert_eq!(
            redact_url("https://hub.invalid/base?token=ahpx_secret#frag"),
            "https://hub.invalid/base"
        );
        assert!(!redact_url("ht!tp://u:p@ss@host").contains("p@ss"));
    }

    #[test]
    fn plaintext_urls_prefer_http2_prior_knowledge() {
        assert_eq!(
            preferred_version("http://127.0.0.1:1"),
            HttpVersionPreference::Http2PriorKnowledge
        );
        assert_eq!(
            preferred_version("https://hub.invalid"),
            HttpVersionPreference::Negotiate
        );
    }

    #[test]
    fn the_catalog_only_resolver_carries_key_and_attribution_without_rendering_them() {
        let entry = ServerEntry {
            fallback_urls: Vec::new(),
            url: "http://127.0.0.1:1".to_string(),
            auth_mode: ah_config_types::server::ServerAuthMode::ApiKey,
            api_key: Some("catalog-secret".to_string()),
            api_key_file: None,
            user_id: Some("operator".to_string()),
            enabled: true,
            ca_cert_file: None,
        };
        let target = CatalogOnlyResolver.resolve("hub", &entry).expect("resolves");
        assert_eq!(
            target.auth.method,
            ah_rest_client::AuthMethod::api_key("catalog-secret")
        );
        assert_eq!(target.auth.user_id.as_deref(), Some("operator"));
        assert!(!format!("{target:?}").contains("catalog-secret"));
    }

    #[test]
    fn status_serializes_with_snake_case_states() {
        let entry = ServerEntry {
            fallback_urls: Vec::new(),
            url: "http://127.0.0.1:1".to_string(),
            auth_mode: ah_config_types::server::ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        };
        let mut status = ServerConnectionStatus::new("hub", &entry);
        status.state = ConnectionState::Offline;
        status.last_failure = Some(FailureKind::ProbeFailed);
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["state"], "offline");
        assert_eq!(json["last_failure"], "probe_failed");
        let back: ServerConnectionStatus = serde_json::from_value(json).unwrap();
        assert_eq!(back, status);
    }
}

#[cfg(test)]
mod connect_timeout_tests {
    use super::*;
    use ah_config_types::server::ServerAuthMode;

    /// A catalog entry for `url`, with `fallbacks` as its further addresses.
    fn entry(url: &str, fallbacks: &[&str]) -> ServerEntry {
        ServerEntry {
            url: url.to_string(),
            fallback_urls: fallbacks.iter().map(|f| f.to_string()).collect(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("key".to_string()),
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        }
    }

    #[test]
    fn a_single_address_entry_keeps_its_own_connect_timeout() {
        let config = ServerPoolConfig::default();
        let timeout = connect_timeout_for(&entry("https://hub.home.arpa:39030", &[]), &config);
        assert_eq!(timeout, Duration::from_secs(5));
        assert_ne!(timeout, config.address_attempt_cap);
    }

    #[test]
    fn a_multi_address_entry_is_capped_per_address() {
        let config = ServerPoolConfig::default();
        let timeout = connect_timeout_for(
            &entry("https://hub.home.arpa:39030", &["https://10.0.0.5:39030"]),
            &config,
        );
        assert_eq!(timeout, config.address_attempt_cap);
    }
}
