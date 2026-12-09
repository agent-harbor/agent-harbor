// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **stateless** readers of a session's queue — the hook's single-shot
//! drain and the session's own monitor — answered on the trusted side, and
//! the two routes a reader inside the agent's sandbox reaches that side by.
//!
//! The drain protocol ([`crate::drain_endpoint`]) is served by two hosts:
//!
//! - the **launch's drain endpoint**, a Unix socket the launcher that builds
//!   the sandbox binds outside it for one session and one reader (`ah-cli`'s
//!   `notification_drain`);
//! - the **daemon's session-queue route**, `POST
//!   /api/v1/session-queue/{reader}` ([`SESSION_QUEUE_PATH`]), on the daemon's
//!   token-only session listener, scoped to the session whose capability token
//!   (`AH_SESSION_TOKEN`) the request carries
//!   (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
//!   item 9, option (b)). It exists because a reader in the agent's sandbox
//!   must never open `daemon.sqlite` itself: the file may be encrypted under
//!   the daemon key, and a sandboxed process never gets that key.
//!
//! Both hosts answer a request through [`phase_of`] and [`answer`], so the two
//! routes cannot disagree about which phases a reader may ask for, how far a
//! monitor may record, or what a drain hands out. The daemon's route serves
//! the stateless readers, and `tui-inject`'s wait alone: the two-phase
//! readers (`proxy-inject`, `tui-inject`) keep per-endpoint state (the batch
//! a peek showed, the last claim), which only an endpoint bound for one
//! launch holds, so their peeks and claims are served there.
//!
//! [`DrainRoute`] is the client side: a request goes to a socket or to the
//! daemon with the same [`DrainRequest`] and comes back as the same
//! [`DrainResponse`], so a reader picks its route once and speaks one
//! protocol.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent_event_queue::AgentEventQueue;
use crate::agent_session_presence::MonitorPresence;
use crate::agent_session_records::ResolvedAgentSession;
use crate::drain_endpoint::{
    CLIENT_DEADLINE, DrainClientError, DrainOp, DrainRequest, DrainResponse,
    MAX_EVENTS_PER_MONITOR_READ, MAX_RESPONSE_BYTES, PROTOCOL_VERSION, notice_of,
};

/// The daemon's session-queue route: `POST {SESSION_QUEUE_PATH}/{reader}`,
/// where `{reader}` is a [`DaemonQueueReader::segment`].
pub const SESSION_QUEUE_PATH: &str = "/api/v1/session-queue";

/// The `Authorization` scheme of a session capability token (the daemon's
/// `data_auth::SESSION_TOKEN_SCHEME`, repeated here so this crate's client
/// does not depend on the server).
pub const SESSION_TOKEN_SCHEME: &str = "AhSessionToken";

/// A reader the daemon's session-queue route serves. The reader is the last
/// path segment, never a field of the request body ([`DrainRequest`] admits
/// none), and the session is the token's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DaemonQueueReader {
    /// The `native-hook` reader: `ah agent notification-hook`'s single-shot
    /// drain.
    Hook,
    /// The session's own `ah agent notifications`: its reads, presence and
    /// delivery records.
    Monitor,
    /// The recorder's injection (`tui-inject`), which only **waits** here for
    /// its session's queue to change (RA-M7a, 3a): it peeks and claims on
    /// its launch's endpoint, which holds the two-phase state. Its wait
    /// records nothing; a monitor's would mark a monitor attached and the
    /// injector's own claims would be refused.
    TuiInject,
}

impl DaemonQueueReader {
    /// The path segment naming the reader: its cursor's (or presence row's)
    /// reader name.
    #[must_use]
    pub fn segment(self) -> &'static str {
        match self {
            Self::Hook => ah_domain_types::notification_readers::HOOK_READER,
            Self::Monitor => crate::agent_session_presence::MONITOR_READER,
            Self::TuiInject => ah_domain_types::tui_inject::TUI_INJECT_READER,
        }
    }

    /// The reader a path segment names, if the route serves it.
    #[must_use]
    pub fn from_segment(segment: &str) -> Option<Self> {
        [Self::Hook, Self::Monitor, Self::TuiInject]
            .into_iter()
            .find(|reader| reader.segment() == segment)
    }
}

/// The stateless reader a request is answered for, with what its drain is
/// bounded by. The host fixes it (the endpoint when it is bound, the daemon
/// from the path), never the request.
#[derive(Debug, Clone, Copy)]
pub enum StatelessReader<'a> {
    /// A single-shot drain under the reader `name`, starting after the
    /// readers in `floors`, handing at most `batch` events.
    Drain {
        /// The reader's name (its cursor).
        name: &'a str,
        /// The readers whose deliveries the batch skips.
        floors: &'a [&'a str],
        /// The most events one drain hands out.
        batch: usize,
    },
    /// The session's own monitor.
    Monitor,
    /// A reader that only waits for its session's queue to change, under
    /// the reader `name`, and records nothing: it reads elsewhere
    /// ([`DaemonQueueReader::TuiInject`]).
    Waiter {
        /// The reader's name.
        name: &'a str,
    },
}

/// What a validated request asks a stateless reader's host to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderPhase {
    /// Drain the next batch (the hook).
    Drain,
    /// Record the monitor alive, having written out events `through`.
    Heartbeat(u64),
    /// Record that the monitor is about to write out events `through`.
    RecordDelivery(u64),
    /// Read the events after `through` (the monitor's stream).
    Read(u64),
    /// Withdraw the monitor's presence.
    Withdraw,
    /// Record the monitor alive at `through`, then wait for the queue to
    /// change past `after`, at most `max`.
    Wait {
        through: u64,
        after: u64,
        max: std::time::Duration,
    },
    /// Wait for the queue to change past `after`, at most `max`, recording
    /// nothing (a [`StatelessReader::Waiter`]).
    Watch {
        after: u64,
        max: std::time::Duration,
    },
}

/// Check `request` against what `reader` admits: the protocol version, and
/// exactly the positions its phase moves. A field another phase uses is
/// refused, not ignored.
///
/// # Errors
///
/// The refusal's reason, for a [`DrainResponse::Refused`].
pub fn phase_of(
    reader: StatelessReader<'_>,
    request: &DrainRequest,
) -> Result<ReaderPhase, String> {
    if request.protocol != PROTOCOL_VERSION {
        return Err(format!(
            "this endpoint speaks protocol {PROTOCOL_VERSION} and the request announced {}",
            request.protocol
        ));
    }
    if request.op == Some(DrainOp::Wait) {
        return match (
            reader,
            request.from,
            request.to,
            request.through,
            request.version,
            request.max_ms,
        ) {
            (StatelessReader::Monitor, None, None, Some(through), Some(after), Some(max_ms)) => {
                Ok(ReaderPhase::Wait {
                    through,
                    after,
                    max: std::time::Duration::from_millis(max_ms)
                        .min(crate::drain_endpoint::MAX_WAIT),
                })
            }
            // A waiter names no position: it has none here, and its wait
            // records nothing.
            (StatelessReader::Waiter { .. }, None, None, None, Some(after), Some(max_ms)) => {
                Ok(ReaderPhase::Watch {
                    after,
                    max: std::time::Duration::from_millis(max_ms)
                        .min(crate::drain_endpoint::MAX_WAIT),
                })
            }
            (StatelessReader::Waiter { name }, ..) => Err(format!(
                "the {name} reader's wait names the queue version it saw and how long to hold, \
                 and no position"
            )),
            _ => Err(
                "a wait is the session's own monitor's, naming the position it is through, the \
                 queue version it saw and how long to hold"
                    .to_string(),
            ),
        };
    }
    if request.version.is_some() || request.max_ms.is_some() {
        return Err("`version` and `max_ms` belong to a monitor's wait only".to_string());
    }
    match (
        reader,
        request.op,
        request.from,
        request.to,
        request.through,
    ) {
        (StatelessReader::Drain { .. }, None, None, None, None) => Ok(ReaderPhase::Drain),
        (StatelessReader::Drain { .. }, ..) => Err(
            "the hook's endpoint drains in one shot; it admits `{\"protocol\":1}` only".to_string(),
        ),
        (StatelessReader::Monitor, Some(DrainOp::Heartbeat), None, None, Some(through)) => {
            Ok(ReaderPhase::Heartbeat(through))
        }
        (StatelessReader::Monitor, Some(DrainOp::RecordDelivery), None, None, Some(through)) => {
            Ok(ReaderPhase::RecordDelivery(through))
        }
        (StatelessReader::Monitor, Some(DrainOp::Read), None, None, Some(through)) => {
            Ok(ReaderPhase::Read(through))
        }
        (StatelessReader::Monitor, Some(DrainOp::Withdraw), None, None, None) => {
            Ok(ReaderPhase::Withdraw)
        }
        (StatelessReader::Monitor, ..) => Err(
            "the monitor's endpoint admits a heartbeat, a delivery record or a read naming the \
             position it is through, or a withdrawal"
                .to_string(),
        ),
        (StatelessReader::Waiter { name }, ..) => Err(format!(
            "the {name} reader only waits here; it reads on its launch's endpoint"
        )),
    }
}

/// The session's queue and presence rows, already resolved to the one
/// session the host is scoped to: everything [`answer`] acts on.
pub struct ScopedSessionQueue<'a> {
    /// The session's queue (an empty allowlist: a reader appends nothing).
    pub queue: &'a AgentEventQueue,
    /// The monitor presence rows of the same store.
    pub presence: &'a MonitorPresence,
    /// The session, as its record spells it, in its own organization.
    pub target: &'a ResolvedAgentSession,
    /// Where the host holds a reader's wait.
    pub waits: ChangeWaits<'a>,
}

/// How long a launcher's endpoint pauses before answering a wait the daemon
/// could not hold ([`ChangeWaits::Daemon`]): the session monitor's own poll
/// interval, so a monitor whose launcher is past its share of held reads polls
/// as it would with no held wait at all.
pub const UNHELD_WAIT_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);

/// Where a host holds a reader's wait ([`ReaderPhase::Wait`],
/// [`ReaderPhase::Watch`]) until the session's queue changes.
#[derive(Clone, Copy)]
pub enum ChangeWaits<'a> {
    /// On the change signals of the process that writes the session's queue
    /// (`queue_signal`): the daemon's.
    Signals(&'a crate::queue_signal::QueueSignals),
    /// At the daemon that writes it, as a held forwarded read naming the
    /// version the reader saw (`specs/Agent-Notification-Channel.md` § "The
    /// forwarded read"): a launcher's endpoint on a hub whose queue is in
    /// PostgreSQL, which reaches that queue only through the daemon.
    Daemon(&'a dyn crate::QueueWriteForwarder),
    /// Nowhere: the host does not see the writes (a launcher's endpoint on a
    /// host whose queue is in the daemon's SQLite file), so it refuses a wait
    /// and the reader polls.
    Refused,
}

/// Answer one validated phase for `reader` against `scoped`.
///
/// A monitor's position is bounded by the session's newest event: a monitor
/// can only have written out events that exist, so a position past the
/// newest (a monitor started with a `--since` ahead of the queue) is recorded
/// as the newest. Recording it as given would make the Active Proxy note skip
/// events that are not queued yet.
///
/// # Errors
///
/// The reason the phase could not be served, for a
/// [`DrainResponse::Refused`].
pub async fn answer(
    scoped: &ScopedSessionQueue<'_>,
    reader: StatelessReader<'_>,
    phase: ReaderPhase,
) -> Result<DrainResponse, String> {
    let target = scoped.target;
    let now = chrono::Utc::now();
    let bounded = |through: u64| async move {
        let newest = scoped
            .queue
            .latest_id(&target.org_id, &target.session_id)
            .await
            .map_err(|error| format!("the session queue cannot be read: {error}"))?;
        Ok::<u64, String>(through.min(newest))
    };
    match (reader, phase) {
        (
            StatelessReader::Drain {
                name,
                floors,
                batch,
            },
            ReaderPhase::Drain,
        ) => {
            let drained = scoped
                .queue
                .drain_for_reader_above(&target.org_id, &target.session_id, name, floors, batch)
                .await
                .map_err(|error| format!("the drain failed: {error}"))?;
            Ok(DrainResponse::Drained {
                session_id: target.session_id.clone(),
                notices: drained.events.iter().map(notice_of).collect(),
                remaining: drained.remaining,
            })
        }
        (StatelessReader::Monitor, ReaderPhase::Heartbeat(through)) => {
            let through = bounded(through).await?;
            scoped
                .presence
                .heartbeat(&target.org_id, &target.session_id, through, now)
                .await
                .map_err(|error| format!("the heartbeat could not be recorded: {error}"))?;
            Ok(DrainResponse::Acknowledged)
        }
        (StatelessReader::Monitor, ReaderPhase::RecordDelivery(through)) => {
            let through = bounded(through).await?;
            let note_position = scoped
                .presence
                .record_delivery_above(
                    &target.org_id,
                    &target.session_id,
                    &ah_domain_types::tui_inject::AGENT_INJECTING_READERS,
                    through,
                    now,
                )
                .await
                .map_err(|error| format!("the delivery could not be recorded: {error}"))?;
            Ok(DrainResponse::MonitorRecorded { note_position })
        }
        (StatelessReader::Monitor, ReaderPhase::Read(through)) => {
            // The lifecycle is the target's, read before the events (the host
            // resolved the session record first), so `ended` with nothing
            // remaining means every event appended before the end is here.
            let mut events = scoped
                .queue
                .read_from(&target.org_id, &target.session_id, through)
                .await
                .map_err(|error| format!("the session queue cannot be read: {error}"))?;
            let remaining = events.len().saturating_sub(MAX_EVENTS_PER_MONITOR_READ);
            events.truncate(MAX_EVENTS_PER_MONITOR_READ);
            Ok(DrainResponse::MonitorEvents {
                session_id: target.session_id.clone(),
                ended: target.lifecycle.has_ended(),
                events,
                remaining,
            })
        }
        (
            StatelessReader::Monitor,
            ReaderPhase::Wait {
                through,
                after,
                max,
            },
        ) => {
            // Refused before anything is recorded, so a monitor that falls
            // back to polling keeps its own heartbeat.
            waits_of(scoped)?;
            // An ended session is a change the queue signals do not carry
            // (its status is written outside the queue): answered at once,
            // so the monitor reads the end within one wait, and nothing is
            // recorded for it.
            if target.lifecycle.has_ended() {
                return Ok(ended(after));
            }
            // Alive now, on receipt: a monitor that dies during the hold
            // must not be kept present by the answer. At most once per
            // heartbeat interval, as the monitor's own heartbeat was, so a
            // short backstop's frequent waits do not write more often.
            if presence_refresh_due(&target.org_id, &target.session_id) {
                let through = bounded(through).await?;
                scoped
                    .presence
                    .heartbeat(&target.org_id, &target.session_id, through, now)
                    .await
                    .map_err(|error| format!("the heartbeat could not be recorded: {error}"))?;
            }
            hold(scoped.waits, target, after, max).await
        }
        // A waiter's wait: the same hold, recording nothing (RA-M7a, 3a).
        (StatelessReader::Waiter { .. }, ReaderPhase::Watch { after, max }) => {
            waits_of(scoped)?;
            if target.lifecycle.has_ended() {
                return Ok(ended(after));
            }
            hold(scoped.waits, target, after, max).await
        }
        (StatelessReader::Monitor, ReaderPhase::Withdraw) => {
            scoped
                .presence
                .withdraw(&target.org_id, &target.session_id)
                .await
                .map_err(|error| format!("the withdrawal could not be recorded: {error}"))?;
            Ok(DrainResponse::Acknowledged)
        }
        (_, phase) => Err(format!("this reader does not serve {phase:?}")),
    }
}

/// Whether a wait received for the session now should record the monitor
/// alive: when no wait did within [`crate::MONITOR_PRESENCE_HEARTBEAT`]. The
/// record is what a monitor's own heartbeat wrote at that interval, so the
/// presence row is no fresher or staler than before, and a lapse still shows
/// within the presence's lifetime. Entries older than that lifetime go.
/// Whether the host can hold a wait, or why not.
fn waits_of(scoped: &ScopedSessionQueue<'_>) -> Result<(), String> {
    match scoped.waits {
        ChangeWaits::Refused => Err(
            "this endpoint does not see the session's writes, so it cannot wait; poll instead"
                .to_string(),
        ),
        ChangeWaits::Signals(_) | ChangeWaits::Daemon(_) => Ok(()),
    }
}

/// A wait's answer for an ended session: changed, so the reader reads now.
fn ended(after: u64) -> DrainResponse {
    DrainResponse::Waited {
        changed: true,
        version: after,
    }
}

/// Hold a wait on the session's queue until it changes past `after` or
/// `max` passes.
///
/// # Errors
///
/// Through the daemon: why it could not be asked, or that none answers.
async fn hold(
    waits: ChangeWaits<'_>,
    target: &ResolvedAgentSession,
    after: u64,
    max: std::time::Duration,
) -> Result<DrainResponse, String> {
    match waits {
        ChangeWaits::Signals(signals) => {
            let outcome = signals.wait(&target.org_id, &target.session_id, after, max).await;
            Ok(DrainResponse::Waited {
                changed: outcome.changed,
                version: outcome.version,
            })
        }
        ChangeWaits::Daemon(forwarder) => {
            let asked = std::time::Instant::now();
            // Past every event: a change ends the hold and the reader reads
            // it with its own request, as after a held wait on signals.
            let answer = crate::forward_read(
                forwarder,
                &target.org_id,
                &target.session_id,
                crate::EventId::MAX,
                Some(after),
                max,
            )
            .await
            .map_err(|error| format!("the daemon could not hold the wait: {error}"))?
            .ok_or_else(|| {
                "the daemon does not answer, and this hub keeps the notification queue in \
                 PostgreSQL; retry"
                    .to_string()
            })?;
            // Unchanged before the wait ran out: the daemon held none, because
            // this process already holds its share of held reads
            // (`READ_MAX_WAITS_PER_PEER`). The reader would ask again at once,
            // so the answer waits [`UNHELD_WAIT_PAUSE`] first: its reader
            // polls at that rate, not at the round trip's (ra-cli-start's
            // review of the readers, 3a).
            let elapsed = asked.elapsed();
            if answer.unchanged && elapsed < max {
                tokio::time::sleep(UNHELD_WAIT_PAUSE.min(max - elapsed)).await;
            }
            Ok(DrainResponse::Waited {
                changed: !answer.unchanged,
                version: answer.version,
            })
        }
        ChangeWaits::Refused => Err("this endpoint cannot wait; poll instead".to_string()),
    }
}

fn presence_refresh_due(org_id: &str, session_id: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    static LAST: OnceLock<Mutex<HashMap<(String, String), Instant>>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let now = Instant::now();
    last.retain(|_, at| now.duration_since(*at) < crate::MONITOR_PRESENCE_TTL);
    let key = (org_id.to_string(), session_id.to_string());
    let due = last
        .get(&key)
        .is_none_or(|at| now.duration_since(*at) >= crate::MONITOR_PRESENCE_HEARTBEAT);
    if due {
        last.insert(key, now);
    }
    due
}

/// The daemon's session-queue route for one reader, as a session reaches it:
/// the session listener's root and the session's capability token.
#[derive(Clone, PartialEq, Eq)]
pub struct DaemonQueueRoute {
    /// `http://<listener>/`, ending with `/` (the daemon's
    /// `data_auth::session_listener_root` of `AH_DAEMON_SESSION_URL`).
    base: String,
    /// The session's capability token. Never logged ([`std::fmt::Debug`]
    /// redacts it).
    token: String,
    /// The reader the route is for.
    reader: DaemonQueueReader,
}

impl std::fmt::Debug for DaemonQueueRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonQueueRoute")
            .field("base", &self.base)
            .field("token", &"<redacted>")
            .field("reader", &self.reader)
            .finish()
    }
}

impl DaemonQueueRoute {
    /// The route of `reader` on the listener at `base` (its root, ending with
    /// `/`), presenting `token`.
    #[must_use]
    pub fn new(
        base: impl Into<String>,
        token: impl Into<String>,
        reader: DaemonQueueReader,
    ) -> Self {
        let mut base = base.into();
        if !base.ends_with('/') {
            base.push('/');
        }
        Self {
            base,
            token: token.into(),
            reader,
        }
    }

    /// The route of `reader` for the session this process runs in: the
    /// capability token (`AH_SESSION_TOKEN`) and the daemon's session
    /// listener (`AH_DAEMON_SESSION_URL`, the listener's `…/api/v1` or its
    /// bare origin) of the environment. `None` without a token, without a
    /// listener, or when the listener is not a plain `http://` URL: a session
    /// that cannot reach the daemon keeps its other routes.
    #[must_use]
    pub fn from_env(reader: DaemonQueueReader) -> Option<Self> {
        let token = ah_proc_contain::server_secrets::var("AH_SESSION_TOKEN").ok()?;
        let url = std::env::var("AH_DAEMON_SESSION_URL").ok()?;
        Self::from_credentials(reader, &url, &token)
    }

    /// [`Self::from_env`] over explicit values.
    #[must_use]
    pub fn from_credentials(reader: DaemonQueueReader, url: &str, token: &str) -> Option<Self> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        let mut url = url::Url::parse(url.trim()).ok()?;
        if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        // The value is the listener's `…/api/v1`; the route's path starts at
        // the listener's root, so neither spelling doubles the prefix.
        let path = url.path().trim_end_matches('/').to_string();
        let path = path.strip_suffix("/api/v1").unwrap_or(&path).to_string();
        url.set_path(&format!("{path}/"));
        url.set_query(None);
        url.set_fragment(None);
        Some(Self::new(url.to_string(), token, reader))
    }

    /// The URL a request is posted to.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "{}{}/{}",
            self.base,
            SESSION_QUEUE_PATH.trim_start_matches('/'),
            self.reader.segment()
        )
    }

    /// The reader the route is for.
    #[must_use]
    pub fn reader(&self) -> DaemonQueueReader {
        self.reader
    }
}

/// Where a reader sends its drain requests: the launch's endpoint or the
/// daemon's session-queue route. Both answer the same protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainRoute {
    /// The launch's drain endpoint, a Unix socket.
    Socket(PathBuf),
    /// The daemon's session-queue route.
    Daemon(DaemonQueueRoute),
}

impl DrainRoute {
    /// A short description for logs (a socket path or a URL; never the
    /// token).
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Socket(socket) => socket.display().to_string(),
            Self::Daemon(route) => route.url(),
        }
    }

    /// Whether this is the daemon's route.
    #[must_use]
    pub fn is_daemon(&self) -> bool {
        matches!(self, Self::Daemon(_))
    }
}

/// Send one `request` over `route` and read its answer, bounded by
/// [`CLIENT_DEADLINE`].
///
/// # Errors
///
/// [`DrainClientError::Unreachable`] when nothing could be reached (a socket
/// nobody listens on, a daemon whose listener refuses the connection):
/// nothing was done, so the caller may take another route.
/// [`DrainClientError::Exchange`] for anything after the request may have
/// been received, including a daemon's refusal of the token (an HTTP error
/// status). A [`DrainResponse::Refused`] is a response, not an error.
pub async fn exchange_route(
    route: &DrainRoute,
    request: &DrainRequest,
) -> Result<DrainResponse, DrainClientError> {
    match route {
        DrainRoute::Socket(socket) => crate::drain_endpoint::exchange(socket, request).await,
        DrainRoute::Daemon(route) => exchange_daemon(route, request).await,
    }
}

/// [`exchange_route`] for the daemon's route.
async fn exchange_daemon(
    route: &DaemonQueueRoute,
    request: &DrainRequest,
) -> Result<DrainResponse, DrainClientError> {
    let url = route.url();
    let endpoint = PathBuf::from(&url);
    let failed = |reason: String| DrainClientError::Exchange {
        socket: endpoint.clone(),
        reason,
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // The session listener is on loopback or the slirp host address; a
        // proxy configured for the agent's own traffic must not see the
        // token.
        .no_proxy()
        .timeout(CLIENT_DEADLINE)
        .connect_timeout(CLIENT_DEADLINE)
        .build()
        .map_err(|error| failed(format!("build the HTTP client: {error}")))?;
    let sent = client
        .post(&url)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("{SESSION_TOKEN_SCHEME} {}", route.token),
        )
        .json(request)
        .send()
        .await;
    let response = match sent {
        Ok(response) => response,
        // A connect failure: the request never reached the daemon.
        Err(error) if error.is_connect() => {
            return Err(DrainClientError::Unreachable {
                socket: endpoint,
                source: std::io::Error::new(std::io::ErrorKind::ConnectionRefused, error),
            });
        }
        Err(error) => return Err(failed(format!("send the request: {error}"))),
    };
    let status = response.status();
    if response.content_length().is_some_and(|length| length > MAX_RESPONSE_BYTES) {
        return Err(failed(format!(
            "the answer is larger than {MAX_RESPONSE_BYTES} bytes"
        )));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| failed(format!("read the answer: {error}")))?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(failed(format!(
            "the answer is larger than {MAX_RESPONSE_BYTES} bytes"
        )));
    }
    if !status.is_success() {
        // A problem document's `detail` names the refusal; the body carries
        // no event text on an error status.
        let detail = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value.get("detail").and_then(|d| d.as_str()).map(str::to_string))
            .unwrap_or_default();
        return Err(failed(format!("the daemon answered {status}: {detail}")));
    }
    // The answer may carry event text, which is never logged; the parse error
    // names only the size and the expectation.
    serde_json::from_slice::<DrainResponse>(&body).map_err(|error| {
        failed(format!(
            "the answer ({} bytes) was not one drain response: {error}",
            body.len()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The route of the environment is the listener's root whichever way
    /// the value spells it, and there is none without a token or on a
    /// listener that is not plain http.
    #[test]
    fn the_route_of_the_environment_is_the_listeners_root() {
        let reader = DaemonQueueReader::TuiInject;
        for url in [
            "http://127.0.0.1:9/api/v1",
            "http://127.0.0.1:9/api/v1/",
            "http://127.0.0.1:9",
        ] {
            let route = DaemonQueueRoute::from_credentials(reader, url, " tok ").expect(url);
            assert_eq!(
                route.url(),
                "http://127.0.0.1:9/api/v1/session-queue/tui-inject",
                "{url}"
            );
        }
        assert!(DaemonQueueRoute::from_credentials(reader, "http://127.0.0.1:9", " ").is_none());
        assert!(DaemonQueueRoute::from_credentials(reader, "https://h/api/v1", "t").is_none());
        assert!(DaemonQueueRoute::from_credentials(reader, "http://u:p@h/", "t").is_none());
        assert!(DaemonQueueRoute::from_credentials(reader, "not a url", "t").is_none());
    }

    /// The reader is named by the path, by its cursor's name, and nothing
    /// else is a reader the daemon's route serves.
    #[test]
    fn the_daemon_route_names_exactly_its_readers() {
        assert_eq!(DaemonQueueReader::Hook.segment(), "native-hook");
        assert_eq!(
            DaemonQueueReader::from_segment("native-hook"),
            Some(DaemonQueueReader::Hook)
        );
        assert_eq!(
            DaemonQueueReader::from_segment(DaemonQueueReader::Monitor.segment()),
            Some(DaemonQueueReader::Monitor)
        );
        // The recorder's injection, for its wait alone (RA-M7a, 3a).
        assert_eq!(
            DaemonQueueReader::from_segment("tui-inject"),
            Some(DaemonQueueReader::TuiInject)
        );
        for other in ["proxy-inject", "", "native-hook/../monitor"] {
            assert_eq!(DaemonQueueReader::from_segment(other), None, "{other}");
        }
        let route = DaemonQueueRoute::new("http://127.0.0.1:9/", "secret", DaemonQueueReader::Hook);
        assert_eq!(
            route.url(),
            "http://127.0.0.1:9/api/v1/session-queue/native-hook"
        );
        assert!(!format!("{route:?}").contains("secret"));
    }

    /// Each stateless reader admits exactly its phases, each with exactly
    /// the positions it moves.
    #[test]
    fn a_stateless_reader_admits_only_its_own_phases() {
        let hook = StatelessReader::Drain {
            name: "native-hook",
            floors: &[],
            batch: 8,
        };
        assert_eq!(
            phase_of(hook, &DrainRequest::current()),
            Ok(ReaderPhase::Drain)
        );
        assert!(phase_of(hook, &DrainRequest::phase(DrainOp::Peek, None, None)).is_err());
        assert!(phase_of(hook, &DrainRequest::monitor(DrainOp::Read, Some(0))).is_err());
        let mut old = DrainRequest::current();
        old.protocol = PROTOCOL_VERSION + 1;
        assert!(phase_of(hook, &old).is_err());

        let monitor = StatelessReader::Monitor;
        assert_eq!(
            phase_of(monitor, &DrainRequest::monitor(DrainOp::Read, Some(3))),
            Ok(ReaderPhase::Read(3))
        );
        assert_eq!(
            phase_of(monitor, &DrainRequest::monitor(DrainOp::Heartbeat, Some(2))),
            Ok(ReaderPhase::Heartbeat(2))
        );
        assert_eq!(
            phase_of(
                monitor,
                &DrainRequest::monitor(DrainOp::RecordDelivery, Some(1))
            ),
            Ok(ReaderPhase::RecordDelivery(1))
        );
        assert_eq!(
            phase_of(monitor, &DrainRequest::monitor(DrainOp::Withdraw, None)),
            Ok(ReaderPhase::Withdraw)
        );
        assert!(phase_of(monitor, &DrainRequest::current()).is_err());
        assert!(phase_of(monitor, &DrainRequest::monitor(DrainOp::Read, None)).is_err());
        assert!(phase_of(monitor, &DrainRequest::monitor(DrainOp::Withdraw, Some(1))).is_err());
        assert!(
            phase_of(
                monitor,
                &DrainRequest::phase(DrainOp::Claim, Some(1), Some(2))
            )
            .is_err()
        );

        // The monitor's wait names its position; one without is a waiter's.
        let second = std::time::Duration::from_secs(1);
        assert_eq!(
            phase_of(monitor, &DrainRequest::wait(4, 7, second)),
            Ok(ReaderPhase::Wait {
                through: 4,
                after: 7,
                max: second
            })
        );
        assert!(phase_of(monitor, &DrainRequest::watch(7, second)).is_err());

        // A waiter (`tui-inject` on the daemon's route) only waits, naming no
        // position, its hold capped at MAX_WAIT.
        let waiter = StatelessReader::Waiter { name: "tui-inject" };
        assert_eq!(
            phase_of(waiter, &DrainRequest::watch(7, second)),
            Ok(ReaderPhase::Watch {
                after: 7,
                max: second
            })
        );
        assert_eq!(
            phase_of(
                waiter,
                &DrainRequest::watch(7, std::time::Duration::from_secs(600))
            ),
            Ok(ReaderPhase::Watch {
                after: 7,
                max: crate::drain_endpoint::MAX_WAIT
            })
        );
        for refused in [
            DrainRequest::wait(4, 7, second),
            DrainRequest::current(),
            DrainRequest::monitor(DrainOp::Read, Some(0)),
            DrainRequest::monitor(DrainOp::Heartbeat, Some(0)),
            DrainRequest::monitor(DrainOp::Withdraw, None),
            DrainRequest::phase(DrainOp::Peek, None, None),
            DrainRequest::phase(DrainOp::Claim, Some(1), Some(2)),
        ] {
            assert!(phase_of(waiter, &refused).is_err(), "{refused:?}");
        }
    }
}
