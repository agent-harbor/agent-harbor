// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seeded history and the replayed workload.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, RecData, Record};
use ah_rest_api_contract::direct_sessions::{
    DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration,
};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use anyhow::{Context, Result, bail};
use futures::StreamExt;
use reqwest::{Method, RequestBuilder, StatusCode};

use crate::Args;
use crate::prng::Prng;
use crate::proc_sample::{self, ProcSample};

/// The binary append's content type and headers (`ah-rest-client`'s
/// `recording_append`, Fleet-Session-Archive.md § "Upload format").
const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const HEADER_LAST_EVENT_SEQ: &str = "X-AH-Last-Event-Seq";
const HEADER_FRAME_COUNT: &str = "X-AH-Frame-Count";

/// The marker an appended agent event carries, followed by the send time in
/// Unix nanoseconds, so a follower can time the delivery.
const MARKER: &str = "hpb:";

/// How long measured requests still in flight may finish after the window.
const DRAIN: Duration = Duration::from_secs(60);

/// Seeding appends batches of about this many bytes.
const SEED_BATCH_BYTES: usize = 256 * 1024;

/// Devices the seeded sessions are spread over (production: 16 hosts).
const DEVICES: usize = 16;

/// The hub under test.
pub struct Hub {
    http: reqwest::Client,
    base: String,
    authorization: Option<String>,
    /// The credential for the hub's data endpoints ([`is_data_endpoint`]),
    /// from [`DATA_AUTHORIZATION_ENV`].
    data_authorization: Option<String>,
}

/// Environment variable holding the `Authorization` value for the hub's data
/// endpoints, e.g. `AhUiToken <token>` from `ah webui --gui-token`
/// (`bench/hub-hot-paths/run.sh --data-credential` sets it). It is read from
/// the environment rather than a flag so the secret never appears in a
/// process listing.
pub const DATA_AUTHORIZATION_ENV: &str = "AH_LOADGEN_DATA_AUTHORIZATION";

/// Whether `path` (below `/api/v1`) is an SDS5 data endpoint the load
/// generator calls. A data endpoint never takes the unauthenticated
/// tenant-zero path (`ah_rest_server::data_auth`, SDS-AREQ5), so without a
/// data credential every request to it is refused at the auth check and its
/// handler never runs.
fn is_data_endpoint(path: &str) -> bool {
    path == "/account-limits"
        || path.starts_with("/account-limits/")
        || path.starts_with("/account-limits?")
}

impl Hub {
    pub fn new(http: reqwest::Client, args: &Args) -> Result<Self> {
        let base = args.base_url.trim_end_matches('/').to_string();
        if !base.starts_with("http://") && !base.starts_with("https://") {
            bail!("--base-url must start with http:// or https://");
        }
        Ok(Self {
            http,
            base,
            authorization: args.authorization.clone(),
            data_authorization: std::env::var(DATA_AUTHORIZATION_ENV)
                .ok()
                .filter(|value| !value.is_empty()),
        })
    }

    /// Whether a credential for the data endpoints is configured (its own,
    /// or the general `--authorization`).
    pub fn has_data_credential(&self) -> bool {
        self.data_authorization.is_some() || self.authorization.is_some()
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut request = self.http.request(method, format!("{}/api/v1{path}", self.base));
        let authorization = if is_data_endpoint(path) {
            self.data_authorization.as_ref().or(self.authorization.as_ref())
        } else {
            self.authorization.as_ref()
        };
        if let Some(value) = authorization {
            request = request.header(reqwest::header::AUTHORIZATION, value);
        }
        request
    }

    pub async fn wait_healthy(&self, within: Duration) -> Result<()> {
        let deadline = Instant::now() + within;
        loop {
            if let Ok(response) = self.request(Method::GET, "/healthz").send().await {
                if response.status().is_success() {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                bail!("the hub at {} did not become healthy", self.base);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn register(&self, session: &SessionSpec, status: SessionStatus) -> Result<()> {
        let mut registration = DirectSessionRegistration::bare(status.clone());
        registration.agent = Some("claude-code".to_string());
        registration.host = Some(session.device.clone());
        registration.description = Some(format!("hub-perf load session {}", session.id));
        if status.is_terminal() {
            registration.ended_at = Some(chrono::Utc::now());
        }
        let response = self
            .request(Method::PUT, &format!("/sessions/{}/direct", session.id))
            .header(DIRECT_SESSION_ORIGIN_HEADER, &session.device)
            .json(&registration)
            .send()
            .await
            .context("register a direct session")?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            bail!(
                "registering {} answered {status}: {}",
                session.id,
                truncate(&body, 300)
            );
        }
        Ok(())
    }

    async fn append(&self, session: &SessionSpec, batch: &Batch) -> Result<StatusCode> {
        let response = self
            .request(
                Method::POST,
                &format!("/sessions/{}/recording/append", session.id),
            )
            .header(DIRECT_SESSION_ORIGIN_HEADER, &session.device)
            .header(reqwest::header::CONTENT_TYPE, AHR_FRAMES_CONTENT_TYPE)
            .header(HEADER_LAST_EVENT_SEQ, batch.last_seq.to_string())
            .header(HEADER_FRAME_COUNT, batch.frame_count.to_string())
            .body(batch.bytes.clone())
            .send()
            .await?;
        let status = response.status();
        // Drain the body so the connection is reused.
        let _ = response.bytes().await;
        Ok(status)
    }
}

/// One seeded session.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub id: String,
    pub device: String,
    /// Recording bytes to seed.
    pub seed_bytes: usize,
}

/// The sessions of a run.
pub struct Plan {
    pub historical: Vec<SessionSpec>,
    pub active: Vec<SessionSpec>,
}

impl Plan {
    pub fn new(args: &Args) -> Self {
        let mut rng = Prng::fork(args.rng_seed, 1);
        // Recording sizes: production p50 0.6 MB, p90 5.5 MB; the reference
        // workload rounds that to p50 1 MB, p90 6 MB, scaled with history.
        let p50 = 1_000_000.0 * args.scale.min(1.0);
        let p90 = 6_000_000.0 * args.scale.min(1.0);
        let spec = |kind: &str, i: usize, rng: &mut Prng| SessionSpec {
            id: format!("{}-{kind}-{i:06}", args.seed_tag),
            device: format!("{}-device-{:02}", args.seed_tag, i % DEVICES),
            seed_bytes: (rng.lognormal_p50_p90(p50, p90) as usize)
                .clamp(4 * 1024, 64 * 1024 * 1024),
        };
        let historical = (0..args.historical_count()).map(|i| spec("h", i, &mut rng)).collect();
        let mut active: Vec<SessionSpec> =
            (0..args.active).map(|i| spec("a", i, &mut rng)).collect();
        // One large active recording (production: 562 MB).
        if let Some(first) = active.first_mut() {
            first.seed_bytes = args.big_recording_mb * 1024 * 1024;
        }
        Self { historical, active }
    }
}

/// A batch of length-prefixed AHR frames.
struct Batch {
    bytes: Vec<u8>,
    frame_count: usize,
    last_seq: u64,
}

/// Per-session sequence and PTY offset counters.
struct SessionCursor {
    next_seq: u64,
    pty_offset: u64,
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Printable filler in the shape of terminal output and tool results.
fn filler(rng: &mut Prng, len: usize) -> String {
    const WORDS: &[&str] = &[
        "cargo",
        "build",
        "Compiling",
        "ah-rest-server",
        "warning:",
        "unused",
        "variable",
        "src/",
        "handlers",
        "sessions.rs",
        "test",
        "ok",
        "passed",
        "finished",
        "release",
        "target",
        "fn",
        "let",
        "match",
        "Result",
        "async",
        "await",
        "error[E0599]:",
        "help:",
        "=",
        "->",
        "{",
        "}",
    ];
    let mut out = String::with_capacity(len + 16);
    while out.len() < len {
        out.push_str(WORDS[rng.range(0, WORDS.len())]);
        out.push(if rng.range(0, 12) == 0 { '\n' } else { ' ' });
    }
    out.truncate(len);
    out
}

/// A batch of about `target` bytes ending with an agent event that carries
/// the send-time marker. Every frame takes one sequence number. With
/// `with_pty`, about 70 % of the bytes are PTY data records first (an in-VM
/// session's recording, and the seeded history); without it, every frame is
/// an agent event, so `event_idx` is gapless (a fleet daemon's live upload).
fn make_batch(cursor: &mut SessionCursor, rng: &mut Prng, target: usize, with_pty: bool) -> Batch {
    let mut bytes = Vec::with_capacity(target + 1024);
    let mut frame_count = 0usize;
    let push = |record: &Record, bytes: &mut Vec<u8>| {
        let mut body = Vec::new();
        record.write_to(&mut body).expect("serialize a record into memory");
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&body);
    };
    let ts = now_ns();
    // About 70 % of the bytes as PTY output, in chunks of up to 16 KB.
    let mut pty_left = if with_pty { target * 7 / 10 } else { 0 };
    while pty_left > 0 {
        let len = pty_left.min(rng.range(512, 16 * 1024));
        let data = filler(rng, len).into_bytes();
        let record = Record::Data(RecData::new(ts, cursor.pty_offset, data));
        cursor.pty_offset += len as u64;
        push(&record, &mut bytes);
        cursor.next_seq += 1;
        frame_count += 1;
        pty_left -= len;
    }
    // The rest as agent events: tool results and log lines.
    let mut event_left = if with_pty {
        target.saturating_sub(target * 7 / 10)
    } else {
        target
    };
    loop {
        let last = event_left <= 4096;
        let len = if last {
            event_left.max(64)
        } else {
            rng.range(256, 4096).min(event_left)
        };
        let message = if last {
            format!("{MARKER}{} {}", now_ns(), filler(rng, len))
        } else {
            filler(rng, len)
        };
        let event = SessionEvent::log(SessionLogLevel::Info, message, None, ts / 1_000_000);
        let payload = serde_json::to_vec(&event).expect("serialize a session event");
        let seq = cursor.next_seq;
        let record = Record::AgentEvent(RecAgentEvent::new(
            ts,
            u32::try_from(seq).unwrap_or(u32::MAX),
            EVENT_TAG_AGENT_MESSAGE,
            payload,
        ));
        push(&record, &mut bytes);
        cursor.next_seq += 1;
        frame_count += 1;
        if last {
            break;
        }
        event_left -= len;
    }
    Batch {
        bytes,
        frame_count,
        last_seq: cursor.next_seq - 1,
    }
}

/// Seed the history and the active sessions' recordings.
pub async fn seed(hub: &Arc<Hub>, plan: &Plan, args: &Args) -> Result<()> {
    let all: Vec<(SessionSpec, bool)> = plan
        .historical
        .iter()
        .map(|s| (s.clone(), true))
        .chain(plan.active.iter().map(|s| (s.clone(), false)))
        .collect();
    let total = all.len();
    let done = Arc::new(AtomicU64::new(0));
    let results = futures::stream::iter(all.into_iter().enumerate())
        .map(|(i, (session, finished))| {
            let hub = Arc::clone(hub);
            let done = Arc::clone(&done);
            let seed = args.rng_seed;
            async move {
                let mut rng = Prng::fork(seed, 1_000 + i as u64);
                hub.register(&session, SessionStatus::Running).await?;
                let mut cursor = SessionCursor {
                    next_seq: 1,
                    pty_offset: 0,
                };
                let mut left = session.seed_bytes;
                while left > 0 {
                    let size = left.min(SEED_BATCH_BYTES);
                    let batch = make_batch(&mut cursor, &mut rng, size, true);
                    let status = hub.append(&session, &batch).await?;
                    if !status.is_success() {
                        bail!("seeding {}: append answered {status}", session.id);
                    }
                    left -= size;
                }
                if finished {
                    hub.register(&session, SessionStatus::Completed).await?;
                }
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_multiple_of(100) || n as usize == total {
                    crate::progress(&format!("seeded {n}/{total}"));
                }
                Ok::<_, anyhow::Error>(())
            }
        })
        .buffer_unordered(args.seed_concurrency.max(1))
        .collect::<Vec<_>>()
        .await;
    let failures: Vec<_> = results.into_iter().filter_map(Result::err).collect();
    if let Some(first) = failures.first() {
        bail!(
            "{} sessions failed to seed; the first: {first:#}",
            failures.len()
        );
    }
    Ok(())
}

/// Latency samples and error counts per target.
///
/// A request is measured when it *starts* inside the measurement window,
/// however long it takes: counting only requests that complete inside the
/// window would drop exactly the slow ones and report a hub as faster than
/// it is. Each request takes a [`Ticket`] when it starts and hands it back
/// with [`Recorder::finish`]; after the window the run drains in-flight
/// requests for a while, and any still open are recorded at their elapsed
/// time and counted as incomplete. Events that are not requests (fan-out
/// deliveries, refusals) are recorded with [`Recorder::record`] while the
/// window is open.
#[derive(Default)]
pub struct Recorder {
    measuring: AtomicBool,
    window: Mutex<(Option<Instant>, Option<Instant>)>,
    next_ticket: AtomicU64,
    inflight: Mutex<HashMap<u64, (&'static str, Instant)>>,
    samples: Mutex<HashMap<&'static str, Vec<u64>>>,
    errors: Mutex<HashMap<&'static str, u64>>,
    incomplete: Mutex<HashMap<&'static str, u64>>,
    timed_out: Mutex<HashMap<&'static str, u64>>,
    /// Failed measured requests by path and cause (an HTTP status code, or
    /// `connection` for a request that got no response).
    errors_by_status: Mutex<HashMap<&'static str, BTreeMap<String, u64>>>,
    ingested_bytes: AtomicU64,
}

/// A request in flight, from [`Recorder::begin`].
pub struct Ticket {
    id: u64,
    target: &'static str,
    started: Instant,
}

fn micros(elapsed: Duration) -> u64 {
    elapsed.as_micros().min(u128::from(u64::MAX)) as u64
}

impl Recorder {
    fn open_window(&self) {
        *self.window.lock().expect("window lock") = (Some(Instant::now()), None);
        self.measuring.store(true, Ordering::Relaxed);
    }

    fn close_window(&self) {
        self.window.lock().expect("window lock").1 = Some(Instant::now());
        self.measuring.store(false, Ordering::Relaxed);
    }

    /// Whether a request that started at `at` is measured.
    fn in_window(&self, at: Instant) -> bool {
        match *self.window.lock().expect("window lock") {
            (Some(start), end) => at >= start && end.is_none_or(|end| at <= end),
            (None, _) => false,
        }
    }

    fn begin(&self, target: &'static str) -> Ticket {
        let id = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        self.inflight.lock().expect("inflight lock").insert(id, (target, started));
        Ticket {
            id,
            target,
            started,
        }
    }

    /// The request of `ticket` ended, successfully or not.
    fn finish(&self, ticket: Ticket, ok: bool) {
        self.inflight.lock().expect("inflight lock").remove(&ticket.id);
        if self.in_window(ticket.started) {
            self.push(ticket.target, ticket.started.elapsed());
            if !ok {
                *self.errors.lock().expect("errors lock").entry(ticket.target).or_default() += 1;
            }
        }
    }

    /// The request of `ticket` failed with `cause` (an HTTP status code, or
    /// `connection`): counted as an error and by cause. A path's first
    /// failure of the run is also printed, so a CI log shows why it fails.
    fn finish_failed(&self, ticket: Ticket, cause: String) {
        let target = ticket.target;
        let measured = self.in_window(ticket.started);
        self.finish(ticket, false);
        let mut by_status = self.errors_by_status.lock().expect("errors_by_status lock");
        let causes = by_status.entry(target).or_default();
        if causes.is_empty() {
            crate::progress(&format!("first failure of {target}: {cause}"));
        }
        if measured {
            *causes.entry(cause).or_default() += 1;
        } else {
            causes.entry(cause).or_default();
        }
    }

    /// The request of `ticket` hit the client's request timeout
    /// (`--request-timeout-secs`). The hub was too slow, which is what the
    /// harness measures, so it is timed at its elapsed time and counted as
    /// timed out, not as an error: errors are real failures (a 4xx or 5xx, a
    /// broken connection). A consumer such as the CI gate treats it like an
    /// incomplete request.
    fn finish_timed_out(&self, ticket: Ticket) {
        self.inflight.lock().expect("inflight lock").remove(&ticket.id);
        if self.in_window(ticket.started) {
            self.push(ticket.target, ticket.started.elapsed());
            *self.timed_out.lock().expect("timed_out lock").entry(ticket.target).or_default() += 1;
        }
    }

    /// The request of `ticket` ended without a result worth timing (the
    /// follower left, the stream was refused by design).
    fn forget(&self, ticket: Ticket) {
        self.inflight.lock().expect("inflight lock").remove(&ticket.id);
    }

    /// Measured requests still in flight.
    fn measured_inflight(&self) -> usize {
        let open: Vec<Instant> = self
            .inflight
            .lock()
            .expect("inflight lock")
            .values()
            .map(|(_, at)| *at)
            .collect();
        open.into_iter().filter(|at| self.in_window(*at)).count()
    }

    /// Record the measured requests still in flight at their elapsed time,
    /// and count them as incomplete.
    fn record_incomplete(&self) {
        let open: Vec<(&'static str, Instant)> =
            self.inflight.lock().expect("inflight lock").drain().map(|(_, v)| v).collect();
        for (target, started) in open {
            if self.in_window(started) {
                self.push(target, started.elapsed());
                *self.incomplete.lock().expect("incomplete lock").entry(target).or_default() += 1;
            }
        }
    }

    fn push(&self, target: &'static str, elapsed: Duration) {
        self.samples
            .lock()
            .expect("samples lock")
            .entry(target)
            .or_default()
            .push(micros(elapsed));
    }

    /// An event that is not a request, recorded while the window is open.
    fn record(&self, target: &'static str, elapsed: Duration) {
        if self.measuring.load(Ordering::Relaxed) {
            self.push(target, elapsed);
        }
    }

    fn error(&self, target: &'static str) {
        if self.measuring.load(Ordering::Relaxed) {
            *self.errors.lock().expect("errors lock").entry(target).or_default() += 1;
        }
    }
}

/// What a run measured.
pub struct Outcome {
    pub samples: HashMap<&'static str, Vec<u64>>,
    pub errors: HashMap<&'static str, u64>,
    /// Measured requests still in flight when the drain ended.
    pub incomplete: HashMap<&'static str, u64>,
    /// Measured requests that hit the client's request timeout.
    pub timed_out: HashMap<&'static str, u64>,
    /// Failed measured requests by path and cause.
    pub errors_by_status: HashMap<&'static str, BTreeMap<String, u64>>,
    /// The account-limits traffic actually run (wrappers, streams): zero
    /// without a data credential.
    pub wrappers_run: (usize, usize),
    /// Whether a credential for the hub's data endpoints was configured.
    pub data_credential: bool,
    pub ingested_bytes: u64,
    pub measured: Duration,
    pub proc_start: Option<ProcSample>,
    pub proc_end: Option<ProcSample>,
    pub max_rss_kb: u64,
}

/// Target names, as HPA-AREQ2 lists them.
pub mod target {
    pub const APPEND: &str = "append";
    pub const FANOUT: &str = "fanout";
    pub const FOLLOW_FIRST_EVENT: &str = "follow_first_event";
    pub const LOAD_GET_SESSION: &str = "load_get_session";
    pub const LOAD_RECENT: &str = "load_recent_history";
    pub const LIST_RUNNING: &str = "list_running";
    pub const LIST_SIDEBAR: &str = "list_sidebar_200";
    pub const LIST_PAGE: &str = "list_page_50";
    pub const INBOX: &str = "inbox";
    pub const WATCH_FIRST_FRAME: &str = "watch_first_frame";
    /// Watch streams the hub refused with 429 (its stream limits).
    pub const WATCH_REFUSED: &str = "watch_refused";
    /// The wrappers' `GET /account-limits` poll (R4).
    pub const ACCOUNT_LIMITS: &str = "account_limits";
    /// The first frame of a wrapper's `/account-limits/events` stream (R4).
    pub const ACCOUNT_LIMITS_EVENTS_FIRST: &str = "account_limits_events_first";

    /// Every timed target, so a report lists a path that got no samples.
    pub const ALL: &[&str] = &[
        APPEND,
        FANOUT,
        FOLLOW_FIRST_EVENT,
        LOAD_GET_SESSION,
        LOAD_RECENT,
        LIST_RUNNING,
        LIST_SIDEBAR,
        LIST_PAGE,
        INBOX,
        WATCH_FIRST_FRAME,
        WATCH_REFUSED,
        ACCOUNT_LIMITS,
        ACCOUNT_LIMITS_EVENTS_FIRST,
    ];
}

/// `--fresh-appending`: register one new running direct session per seeded
/// appending session, on the same device, with an id unique to this run, so
/// that it has no history before the run. Returns the new sessions.
async fn register_fresh_sessions(hub: &Hub, seeded: &[SessionSpec]) -> Result<Vec<SessionSpec>> {
    let run_tag = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut fresh = Vec::with_capacity(seeded.len());
    for session in seeded {
        let spec = fresh_session_spec(session, run_tag);
        hub.register(&spec, SessionStatus::Running).await?;
        fresh.push(spec);
    }
    Ok(fresh)
}

/// The fresh counterpart of a seeded session (see [`register_fresh_sessions`]).
fn fresh_session_spec(seeded: &SessionSpec, run_tag: u64) -> SessionSpec {
    SessionSpec {
        id: format!("{}-fresh-{run_tag}", seeded.id),
        device: seeded.device.clone(),
        seed_bytes: 0,
    }
}

/// The account-limits traffic actually run: none without a data credential
/// for the hub's data endpoints (see [`DATA_AUTHORIZATION_ENV`]).
pub fn effective_wrappers(hub: &Hub, args: &Args) -> (usize, usize) {
    if hub.has_data_credential() {
        (args.wrappers, args.wrapper_streams)
    } else {
        (0, 0)
    }
}

/// Run the workload: warm up, then measure for the configured duration.
/// The session WebUI client `client`'s `card`-th watch card watches. The
/// last `--watch-ended-cards` of a client's cards watch ended (historical)
/// sessions, the others active ones, each spread over its set by the card's
/// global index. With no historical sessions in the plan, every card watches
/// an active one.
fn watched_session<'a>(plan: &'a Plan, args: &Args, client: usize, card: usize) -> &'a SessionSpec {
    let index = client * args.watch_cards + card;
    let ended = args.watch_ended_cards.min(args.watch_cards);
    if card >= args.watch_cards - ended && !plan.historical.is_empty() {
        &plan.historical[index % plan.historical.len()]
    } else {
        &plan.active[index % plan.active.len()]
    }
}

/// Each follower's last SSE event id, keyed `<follower index>:<session id>`
/// (stable across runs with the same arguments and seed).
type FollowCursors = Arc<Mutex<BTreeMap<String, String>>>;

fn follow_cursor_key(follower: usize, session: &str) -> String {
    format!("{follower}:{session}")
}

/// Read `--resume-follow-cursors`'s file; no option means no cursors.
fn load_follow_cursors(path: Option<&std::path::Path>) -> Result<BTreeMap<String, String>> {
    let Some(path) = path else {
        return Ok(BTreeMap::new());
    };
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read the follower cursors {}", path.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("parse the follower cursors {}", path.display()))
}

/// Write `--save-follow-cursors`'s file.
fn save_follow_cursors(path: &std::path::Path, cursors: &BTreeMap<String, String>) -> Result<()> {
    let text = serde_json::to_string_pretty(cursors)?;
    std::fs::write(path, text)
        .with_context(|| format!("write the follower cursors {}", path.display()))
}

/// The `id:` field of an SSE event, if it has one.
fn event_id(event: &[u8]) -> Option<String> {
    event.split(|b| *b == b'\n').find_map(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let value = line.strip_prefix(b"id:")?;
        let value = std::str::from_utf8(value).ok()?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// Whether a run measures from its clients' very first requests: with no
/// warm-up, the measuring window opens before any client task is spawned, so
/// the startup batch (every client opening at once) is always measured.
/// With a warm-up, it opens after the warm-up, as before.
fn measures_from_the_first_request(warmup_secs: u64) -> bool {
    warmup_secs == 0
}

pub async fn run(hub: Arc<Hub>, plan: Plan, args: &Args) -> Result<Outcome> {
    let recorder = Arc::new(Recorder::default());
    let stop = Arc::new(AtomicBool::new(false));
    let mut tasks = tokio::task::JoinSet::new();
    let cursors: FollowCursors = Arc::new(Mutex::new(load_follow_cursors(
        args.resume_follow_cursors.as_deref(),
    )?));

    let mut appending: Vec<SessionSpec> =
        plan.active.iter().take(args.appending.max(1)).cloned().collect();
    if args.fresh_appending {
        appending = register_fresh_sessions(&hub, &appending).await?;
    }
    // On a re-run against a seeded hub, sequence numbers must exceed the
    // hub's high-water mark: start from a time-based base (the hub accepts
    // a gap above it).
    let seq_base = if args.skip_seed {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .saturating_sub(1_790_000_000))
            * 100
            + 1_000_000
    } else {
        // Seeding wrote at most this many frames per session.
        0
    };

    // With no warm-up (the restart-shaped runs), the window opens BEFORE any
    // client task is spawned. The clients' first requests (every card,
    // follower and poller opening at once, as every WebUI reconnects after a
    // production restart) are the number those runs exist to measure.
    // Opening it after the spawns, as a warm-up run does, made their
    // inclusion a scheduling race: a run whose startup batch called
    // `begin()` first measured only the later reopens and looked fast.
    let early = measures_from_the_first_request(args.warmup_secs).then(|| {
        let proc_start = args.hub_pid.and_then(proc_sample::sample);
        recorder.open_window();
        (proc_start, Instant::now())
    });

    // Ingest: Poisson batches at the aggregate rate.
    let per_session_rate = args.ingest_bytes_per_sec as f64 / appending.len() as f64;
    for (i, session) in appending.iter().enumerate() {
        let hub = Arc::clone(&hub);
        let recorder = Arc::clone(&recorder);
        let stop = Arc::clone(&stop);
        let session = session.clone();
        let mut rng = Prng::fork(args.rng_seed, 10_000 + i as u64);
        let seeded_frames = if args.skip_seed {
            0
        } else {
            session.seed_bytes as u64
        };
        let with_pty = args.upload_shape == crate::UploadShape::InVm;
        // A fresh session has no history: its producer numbers from 1.
        let first_seq = if args.fresh_appending {
            1
        } else {
            seq_base + seeded_frames / 64 + 1_000
        };
        tasks.spawn(async move {
            // Seeded frames are at most one per 64 bytes; this lands above them.
            let mut cursor = SessionCursor {
                next_seq: first_seq,
                pty_offset: 1 << 40,
            };
            while !stop.load(Ordering::Relaxed) {
                // Mean one batch a second per session; bursts of up to 16×.
                let interval = rng.exp(1.0);
                tokio::time::sleep(Duration::from_secs_f64(interval.min(10.0))).await;
                let burst = if rng.range(0, 50) == 0 { 16.0 } else { 1.0 };
                let size =
                    ((per_session_rate * interval.max(0.05) * burst) as usize).clamp(256, 1 << 20);
                let batch = make_batch(&mut cursor, &mut rng, size, with_pty);
                let ticket = recorder.begin(target::APPEND);
                let measured = recorder.in_window(ticket.started);
                let ok =
                    matches!(hub.append(&session, &batch).await, Ok(status) if status.is_success());
                if ok && measured {
                    recorder.ingested_bytes.fetch_add(batch.bytes.len() as u64, Ordering::Relaxed);
                }
                recorder.finish(ticket, ok);
            }
        });
    }

    // Followers: half on the five busiest sessions, the rest spread.
    for i in 0..args.followers {
        let session = if i % 2 == 0 {
            appending[i / 2 % appending.len().min(5)].clone()
        } else {
            appending[i % appending.len()].clone()
        };
        let hub = Arc::clone(&hub);
        let recorder = Arc::clone(&recorder);
        let stop = Arc::clone(&stop);
        let cursor = Some((Arc::clone(&cursors), follow_cursor_key(i, &session.id)));
        tasks.spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                follow(&hub, &recorder, &stop, &session.id, None, cursor.as_ref()).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    // Late joiners: open the session, its SSE stream and a history page.
    if args.late_joiners_per_min > 0 {
        let hub = Arc::clone(&hub);
        let recorder = Arc::clone(&recorder);
        let stop = Arc::clone(&stop);
        let active = plan.active.clone();
        let mean = 60.0 / args.late_joiners_per_min as f64;
        let mut rng = Prng::fork(args.rng_seed, 20_000);
        tasks.spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_secs_f64(rng.exp(mean).min(60.0))).await;
                let session = active[rng.range(0, active.len())].id.clone();
                let (hub, recorder, stop) =
                    (Arc::clone(&hub), Arc::clone(&recorder), Arc::clone(&stop));
                tokio::spawn(async move {
                    timed_get(
                        &hub,
                        &recorder,
                        target::LOAD_GET_SESSION,
                        &format!("/sessions/{session}"),
                    )
                    .await;
                    follow(
                        &hub,
                        &recorder,
                        &stop,
                        &session,
                        Some(Duration::from_secs(2)),
                        None,
                    )
                    .await;
                    timed_get(
                        &hub,
                        &recorder,
                        target::LOAD_RECENT,
                        &format!("/sessions/{session}/events/history?limit=200"),
                    )
                    .await;
                });
            }
        });
    }

    // WebUI clients: sidebar every 5 s, SessionContext every 30 s, the inbox
    // when the list changes (every 5 s here), and watch cards.
    for c in 0..args.webui_clients {
        let jitter = Duration::from_millis((c as u64 * 997) % 5_000);
        spawn_poller(
            &mut tasks,
            &hub,
            &recorder,
            &stop,
            target::LIST_SIDEBAR,
            "/sessions?perPage=200",
            5,
            jitter,
        );
        spawn_poller(
            &mut tasks,
            &hub,
            &recorder,
            &stop,
            target::LIST_PAGE,
            "/sessions?perPage=50",
            30,
            jitter,
        );
        spawn_poller(
            &mut tasks,
            &hub,
            &recorder,
            &stop,
            target::INBOX,
            "/inbox",
            5,
            jitter,
        );
        for k in 0..args.watch_cards {
            let session = watched_session(&plan, args, c, k).id.clone();
            let (hub, recorder, stop) =
                (Arc::clone(&hub), Arc::clone(&recorder), Arc::clone(&stop));
            let mut rng = Prng::fork(args.rng_seed, 40_000 + (c * args.watch_cards + k) as u64);
            tasks.spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    // A card stays visible 30-120 s, then the dashboard is
                    // scrolled and it is opened again.
                    let lifetime = Duration::from_secs_f64(30.0 + 90.0 * rng.unit());
                    watch(&hub, &recorder, &stop, &session, lifetime).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        }
    }

    // CLI/TUI pollers: the inbox and the running list.
    for c in 0..args.cli_pollers {
        let jitter = Duration::from_millis((c as u64 * 1_301) % 5_000);
        spawn_poller(
            &mut tasks,
            &hub,
            &recorder,
            &stop,
            target::INBOX,
            "/inbox",
            5,
            jitter,
        );
        spawn_poller(
            &mut tasks,
            &hub,
            &recorder,
            &stop,
            target::LIST_RUNNING,
            "/sessions?status=running&perPage=50",
            // `ah session list` is one-shot; 10 s keeps samples in a short run.
            10,
            jitter,
        );
    }

    // FM25 evaluation schedulers (mgr-substrate@fm-mgr, 2026-11-24): the
    // inbox every 15 s (FLEET_INBOX_POLL) per scheduler host, and per
    // evaluation (a handful a minute fleet-wide) one history page and a fresh
    // inbox read. Claims need waiting items, which a seeded hub has none of.
    for c in 0..args.scheduler_pollers {
        let jitter = Duration::from_millis((c as u64 * 2_731) % 15_000);
        spawn_poller(
            &mut tasks,
            &hub,
            &recorder,
            &stop,
            target::INBOX,
            "/inbox",
            15,
            jitter,
        );
    }
    if args.scheduler_pollers > 0 {
        let (hub, recorder, stop) = (Arc::clone(&hub), Arc::clone(&recorder), Arc::clone(&stop));
        let active = plan.active.clone();
        let mut rng = Prng::fork(args.rng_seed, 30_000);
        tasks.spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_secs_f64(rng.exp(15.0).min(60.0))).await;
                let session = &active[rng.range(0, active.len())].id;
                timed_get(
                    &hub,
                    &recorder,
                    target::LOAD_RECENT,
                    &format!("/sessions/{session}/events/history?limit=200"),
                )
                .await;
                timed_get(&hub, &recorder, target::INBOX, "/inbox").await;
            }
        });
    }

    // Foreground wrappers (ah-redundancy-audit R4): each polls the account
    // limits every 30 s, and some hold the account-limits event stream,
    // reconnecting every 5-15 min. Both are SDS5 data endpoints: without a
    // data credential every request would be refused at the auth check, so
    // the traffic is skipped (and the report's workload says so).
    let (wrappers, wrapper_streams) = effective_wrappers(&hub, args);
    if (wrappers, wrapper_streams) != (args.wrappers, args.wrapper_streams) {
        crate::progress(&format!(
            "no data credential ({DATA_AUTHORIZATION_ENV} unset): skipping the account-limits traffic \
             ({} wrappers, {} streams); run.sh mints one unless --no-data-credential",
            args.wrappers, args.wrapper_streams
        ));
    }
    for w in 0..wrappers {
        match args.wrapper_herd {
            crate::WrapperHerd::Spread => {
                let jitter = Duration::from_millis((w as u64 * 97) % 30_000);
                spawn_poller(
                    &mut tasks,
                    &hub,
                    &recorder,
                    &stop,
                    target::ACCOUNT_LIMITS,
                    "/account-limits",
                    30,
                    jitter,
                );
            }
            crate::WrapperHerd::Burst => {
                let mut rng = Prng::fork(args.rng_seed, 60_000 + w as u64);
                let jitter = Duration::from_secs_f64(rng.unit());
                spawn_poller(
                    &mut tasks,
                    &hub,
                    &recorder,
                    &stop,
                    target::ACCOUNT_LIMITS,
                    "/account-limits",
                    30,
                    jitter,
                );
            }
            crate::WrapperHerd::RaM11 => {
                let (hub, recorder, stop) =
                    (Arc::clone(&hub), Arc::clone(&recorder), Arc::clone(&stop));
                let mut rng = Prng::fork(args.rng_seed, 60_000 + w as u64);
                tasks.spawn(async move {
                    let mut backoff = RaM11Backoff::default();
                    tokio::time::sleep(Duration::from_secs_f64(30.0 * rng.unit())).await;
                    while !stop.load(Ordering::Relaxed) {
                        let outcome = timed_get_outcome(
                            &hub,
                            &recorder,
                            target::ACCOUNT_LIMITS,
                            "/account-limits",
                        )
                        .await;
                        let wait = backoff.next_wait(outcome, &mut rng);
                        sleep_unless_stopped(wait, &stop).await;
                    }
                });
            }
        }
    }
    for w in 0..wrapper_streams {
        let (hub, recorder, stop) = (Arc::clone(&hub), Arc::clone(&recorder), Arc::clone(&stop));
        let mut rng = Prng::fork(args.rng_seed, 50_000 + w as u64);
        tasks.spawn(async move {
            // Spread the first connects over the warm-up.
            tokio::time::sleep(Duration::from_secs_f64(20.0 * rng.unit())).await;
            while !stop.load(Ordering::Relaxed) {
                let lifetime = Duration::from_secs_f64(300.0 + 600.0 * rng.unit());
                hold_stream(
                    &hub,
                    &recorder,
                    &stop,
                    "/account-limits/events",
                    target::ACCOUNT_LIMITS_EVENTS_FIRST,
                    lifetime,
                )
                .await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    let (proc_start, started) = match early {
        Some(opened) => {
            crate::progress("warming up for 0 s (measuring from the clients' first requests)");
            opened
        }
        None => {
            crate::progress(&format!("warming up for {} s", args.warmup_secs));
            tokio::time::sleep(Duration::from_secs(args.warmup_secs)).await;
            let proc_start = args.hub_pid.and_then(proc_sample::sample);
            recorder.open_window();
            (proc_start, Instant::now())
        }
    };
    crate::progress(&format!("measuring for {} s", args.duration_secs));
    let mut max_rss_kb = proc_start.map(|s| s.rss_kb).unwrap_or(0);
    while started.elapsed() < Duration::from_secs(args.duration_secs) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Some(s) = args.hub_pid.and_then(proc_sample::sample) {
            max_rss_kb = max_rss_kb.max(s.rss_kb);
        }
    }
    recorder.close_window();
    let measured = started.elapsed();
    let proc_end = args.hub_pid.and_then(proc_sample::sample);
    // No new work, and let measured requests still in flight finish, for at
    // most DRAIN; the rest are recorded at their elapsed time as incomplete.
    stop.store(true, Ordering::Relaxed);
    let drain_until = Instant::now() + DRAIN.min(Duration::from_secs(args.request_timeout_secs));
    while recorder.measured_inflight() > 0 && Instant::now() < drain_until {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    recorder.record_incomplete();
    if let Some(path) = &args.save_follow_cursors {
        save_follow_cursors(path, &cursors.lock().expect("cursors lock"))?;
    }

    let samples = std::mem::take(&mut *recorder.samples.lock().expect("samples lock"));
    let errors = std::mem::take(&mut *recorder.errors.lock().expect("errors lock"));
    let incomplete = std::mem::take(&mut *recorder.incomplete.lock().expect("incomplete lock"));
    let timed_out = std::mem::take(&mut *recorder.timed_out.lock().expect("timed_out lock"));
    let errors_by_status =
        std::mem::take(&mut *recorder.errors_by_status.lock().expect("errors_by_status lock"));
    Ok(Outcome {
        samples,
        errors,
        incomplete,
        timed_out,
        errors_by_status,
        wrappers_run: (wrappers, wrapper_streams),
        data_credential: hub.has_data_credential(),
        ingested_bytes: recorder.ingested_bytes.load(Ordering::Relaxed),
        measured,
        proc_start,
        proc_end,
        max_rss_kb,
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_poller(
    tasks: &mut tokio::task::JoinSet<()>,
    hub: &Arc<Hub>,
    recorder: &Arc<Recorder>,
    stop: &Arc<AtomicBool>,
    target: &'static str,
    path: &'static str,
    every_secs: u64,
    jitter: Duration,
) {
    let (hub, recorder, stop) = (Arc::clone(hub), Arc::clone(recorder), Arc::clone(stop));
    tasks.spawn(async move {
        tokio::time::sleep(jitter).await;
        let mut ticker = tokio::time::interval(Duration::from_secs(every_secs));
        // A slow hub delays the next poll; it does not stack polls up, as
        // the WebUI's and the TUI's pollers do not.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while !stop.load(Ordering::Relaxed) {
            ticker.tick().await;
            timed_get(&hub, &recorder, target, path).await;
        }
    });
}

async fn timed_get(hub: &Hub, recorder: &Recorder, target: &'static str, path: &str) {
    timed_get_outcome(hub, recorder, target, path).await;
}

/// How a poll ended, as a client's retry policy sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollOutcome {
    Success,
    /// A 5xx, 429, timeout or connect error, with the hub's Retry-After (s).
    Retryable(Option<u64>),
    /// Another 4xx, with the hub's Retry-After (s).
    Refused(Option<u64>),
}

/// Retry-After as whole seconds (the HTTP-date form is not used by the hub).
fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()
}

async fn timed_get_outcome(
    hub: &Hub,
    recorder: &Recorder,
    target: &'static str,
    path: &str,
) -> PollOutcome {
    let ticket = recorder.begin(target);
    let outcome = match hub.request(Method::GET, path).send().await {
        Ok(response) => {
            let status = response.status();
            let retry_after = retry_after_secs(response.headers());
            response.bytes().await.map(|_| (status, retry_after))
        }
        Err(error) => Err(error),
    };
    match outcome {
        Ok((status, _)) if status.is_success() => {
            recorder.finish(ticket, true);
            PollOutcome::Success
        }
        Ok((status, retry_after)) => {
            recorder.finish_failed(ticket, status.as_u16().to_string());
            if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                PollOutcome::Retryable(retry_after)
            } else {
                PollOutcome::Refused(retry_after)
            }
        }
        Err(error) if error.is_timeout() => {
            recorder.finish_timed_out(ticket);
            PollOutcome::Retryable(None)
        }
        Err(_) => {
            recorder.finish_failed(ticket, "connection".to_string());
            PollOutcome::Retryable(None)
        }
    }
}

/// RA-M11's account-limits poll schedule after the first poll (see
/// `Args::wrapper_herd`): U[24, 36 s] after a success; after a retryable
/// failure max(U[24, 36], Retry-After + U[0, step]) with the step 30, 60,
/// 120 s, reset by a success; after another 4xx max(U[24, 36], Retry-After).
#[derive(Debug, Clone, Copy, PartialEq)]
struct RaM11Backoff {
    step_secs: f64,
}

impl Default for RaM11Backoff {
    fn default() -> Self {
        Self {
            step_secs: Self::FIRST_STEP_SECS,
        }
    }
}

impl RaM11Backoff {
    const FIRST_STEP_SECS: f64 = 30.0;
    const MAX_STEP_SECS: f64 = 120.0;
    const RETRY_AFTER_CAP_SECS: u64 = 600;

    fn next_wait(&mut self, outcome: PollOutcome, rng: &mut Prng) -> Duration {
        let period = 24.0 + 12.0 * rng.unit();
        let cap = |r: Option<u64>| r.unwrap_or(0).min(Self::RETRY_AFTER_CAP_SECS) as f64;
        let secs = match outcome {
            PollOutcome::Success => {
                self.step_secs = Self::FIRST_STEP_SECS;
                period
            }
            PollOutcome::Retryable(retry_after) => {
                let wait = period.max(cap(retry_after) + self.step_secs * rng.unit());
                self.step_secs = (self.step_secs * 2.0).min(Self::MAX_STEP_SECS);
                wait
            }
            PollOutcome::Refused(retry_after) => period.max(cap(retry_after)),
        };
        Duration::from_secs_f64(secs)
    }
}

/// Sleep for `wait`, waking early (within a second) once the run stops.
async fn sleep_unless_stopped(wait: Duration, stop: &AtomicBool) {
    let until = Instant::now() + wait;
    while !stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left.min(Duration::from_secs(1))).await;
    }
}

/// Follow a session's SSE stream: time to the first event, then the
/// delivery time of every live marker. With `for_how_long`, a late joiner
/// that leaves after that long.
async fn follow(
    hub: &Hub,
    recorder: &Recorder,
    stop: &AtomicBool,
    session: &str,
    for_how_long: Option<Duration>,
    cursor: Option<&(FollowCursors, String)>,
) {
    let connected_ns = now_ns();
    // Until the first event arrives, the connect is a request in flight: a
    // run that ends first records it as incomplete.
    let mut first_event = Some(recorder.begin(target::FOLLOW_FIRST_EVENT));
    let mut request = hub
        .request(Method::GET, &format!("/sessions/{session}/events"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .timeout(Duration::from_secs(24 * 3600));
    // A follower with a cursor resumes from it, as an EventSource reconnect
    // does (`--resume-follow-cursors`, then the last id received).
    if let Some((cursors, key)) = cursor {
        let saved = cursors.lock().expect("cursors lock").get(key).cloned();
        if let Some(id) = saved {
            request = request.header("Last-Event-ID", id);
        }
    }
    let response = match request.send().await {
        Ok(response) if response.status().is_success() => response,
        _ => {
            if let Some(ticket) = first_event.take() {
                recorder.finish(ticket, false);
            }
            return;
        }
    };
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let deadline = for_how_long.map(|d| Instant::now() + d);
    loop {
        if stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() > d) {
            return;
        }
        let next = match deadline {
            Some(d) => match tokio::time::timeout_at(d.into(), stream.next()).await {
                Ok(next) => next,
                Err(_) => {
                    if let Some(ticket) = first_event.take() {
                        // No event within the late joiner's stay.
                        recorder.finish(ticket, false);
                    }
                    return;
                }
            },
            None => stream.next().await,
        };
        let Some(Ok(chunk)) = next else {
            if let Some(ticket) = first_event.take() {
                // The stream ended before its first event.
                recorder.finish(ticket, false);
            }
            return;
        };
        buffer.extend_from_slice(&chunk);
        while let Some(end) = find_event_end(&buffer) {
            let event: Vec<u8> = buffer.drain(..end).collect();
            if let Some((cursors, key)) = cursor {
                if let Some(id) = event_id(&event) {
                    cursors.lock().expect("cursors lock").insert(key.clone(), id);
                }
            }
            let has_data = event.split(|b| *b == b'\n').any(|line| line.starts_with(b"data:"));
            if !has_data {
                continue;
            }
            if let Some(ticket) = first_event.take() {
                recorder.finish(ticket, true);
            }
            for sent_ns in markers(&event) {
                // Only events sent after this follower connected are live;
                // older markers are the history replay.
                if sent_ns >= connected_ns {
                    let now = now_ns();
                    recorder.record(
                        target::FANOUT,
                        Duration::from_nanos(now.saturating_sub(sent_ns)),
                    );
                }
            }
        }
    }
}

/// Open a `/watch` card stream and time its first frame, then keep it open
/// for `lifetime`, as the WebUI does while the card is visible; the caller
/// opens it again, as when the operator scrolls the dashboard.
async fn watch(
    hub: &Hub,
    recorder: &Recorder,
    stop: &AtomicBool,
    session: &str,
    lifetime: Duration,
) {
    let ticket = recorder.begin(target::WATCH_FIRST_FRAME);
    let response = match hub
        // The WebUI's dashboard cards open the card level (`useSessionCardWatch`).
        .request(
            Method::GET,
            &format!("/sessions/{session}/watch?level=card"),
        )
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .timeout(Duration::from_secs(24 * 3600))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response,
        Ok(response) if response.status() == StatusCode::TOO_MANY_REQUESTS => {
            // The hub's per-credential and per-session stream limits
            // (`ah_rest_server::watch`): a refusal by design, counted apart
            // from failures and not timed. Back off as its Retry-After asks.
            recorder.forget(ticket);
            recorder.error(target::WATCH_REFUSED);
            tokio::time::sleep(Duration::from_secs(5)).await;
            return;
        }
        _ => {
            // A failure (e.g. a hub without the watch route answers 404):
            // back off like `hold_stream`, or the card's loop retries at once
            // and floods the hub with failing requests.
            recorder.finish(ticket, false);
            tokio::time::sleep(Duration::from_secs(5)).await;
            return;
        }
    };
    let mut first_frame = Some(ticket);
    let mut stream = response.bytes_stream();
    let until = Instant::now() + lifetime;
    while !stop.load(Ordering::Relaxed) {
        match tokio::time::timeout_at(until.into(), stream.next()).await {
            Ok(Some(Ok(_))) => {
                if let Some(ticket) = first_frame.take() {
                    recorder.finish(ticket, true);
                }
            }
            // The card's lifetime ended, or the stream did: no first frame
            // by then is a failure.
            _ => {
                if let Some(ticket) = first_frame.take() {
                    recorder.finish(ticket, false);
                }
                return;
            }
        }
    }
}

/// Hold an SSE stream at `path` for `lifetime`, timing its first frame
/// under `target`; a refusal or an error before the first frame is a
/// failure.
async fn hold_stream(
    hub: &Hub,
    recorder: &Recorder,
    stop: &AtomicBool,
    path: &str,
    target: &'static str,
    lifetime: Duration,
) {
    let ticket = recorder.begin(target);
    let response = match hub
        .request(Method::GET, path)
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .timeout(Duration::from_secs(24 * 3600))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response,
        _ => {
            recorder.finish(ticket, false);
            tokio::time::sleep(Duration::from_secs(5)).await;
            return;
        }
    };
    let mut first_frame = Some(ticket);
    let mut stream = response.bytes_stream();
    let until = Instant::now() + lifetime;
    while !stop.load(Ordering::Relaxed) {
        match tokio::time::timeout_at(until.into(), stream.next()).await {
            Ok(Some(Ok(_))) => {
                if let Some(ticket) = first_frame.take() {
                    recorder.finish(ticket, true);
                }
            }
            _ => {
                if let Some(ticket) = first_frame.take() {
                    recorder.finish(ticket, false);
                }
                return;
            }
        }
    }
}

/// The end of the first complete SSE event (after its blank line).
fn find_event_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|i| i + 2)
        .or_else(|| buffer.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4))
}

/// Every `hpb:<unix-ns>` marker in an SSE event.
fn markers(event: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let marker = MARKER.as_bytes();
    let mut i = 0;
    while let Some(pos) = event[i..].windows(marker.len()).position(|w| w == marker) {
        let start = i + pos + marker.len();
        let digits = event[start..].iter().take_while(|b| b.is_ascii_digit()).count();
        if let Ok(ns) = std::str::from_utf8(&event[start..start + digits]).unwrap_or("").parse() {
            out.push(ns);
        }
        i = start + digits;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_sse_events_id_field_is_found() {
        assert_eq!(event_id(b"id: 42.1\ndata: {}\n\n").as_deref(), Some("42.1"));
        assert_eq!(
            event_id(b"event: x\r\nid:7\r\ndata: y\r\n\r\n").as_deref(),
            Some("7")
        );
        assert_eq!(event_id(b"data: no id\n\n"), None);
        assert_eq!(event_id(b"id:\ndata: empty\n\n"), None);
    }

    #[test]
    fn follower_cursors_survive_a_save_and_a_load() {
        let dir = std::env::temp_dir().join(format!("hub-loadgen-cursors-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cursors.json");
        let mut saved = BTreeMap::new();
        saved.insert(follow_cursor_key(3, "s-1"), "120.2".to_owned());
        save_follow_cursors(&path, &saved).unwrap();
        assert_eq!(load_follow_cursors(Some(&path)).unwrap(), saved);
        assert!(load_follow_cursors(None).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn args_with(extra: &[&str]) -> Args {
        let mut argv = vec!["ah-hub-loadgen", "--base-url", "http://127.0.0.1:1"];
        argv.extend_from_slice(extra);
        <Args as clap::Parser>::parse_from(argv)
    }

    #[test]
    fn by_default_every_watch_card_watches_an_active_session() {
        let args = args_with(&[]);
        let plan = Plan::new(&args);
        for client in 0..args.webui_clients {
            for card in 0..args.watch_cards {
                let session = watched_session(&plan, &args, client, card);
                assert!(plan.active.iter().any(|s| s.id == session.id));
            }
        }
    }

    #[test]
    fn watch_ended_cards_points_each_clients_last_cards_at_ended_sessions() {
        let args = args_with(&["--watch-ended-cards", "1"]);
        let plan = Plan::new(&args);
        let mut ended = 0;
        for client in 0..args.webui_clients {
            for card in 0..args.watch_cards {
                let session = watched_session(&plan, &args, client, card);
                let is_ended = plan.historical.iter().any(|s| s.id == session.id);
                assert_eq!(
                    is_ended,
                    card == args.watch_cards - 1,
                    "client {client} card {card}"
                );
                ended += usize::from(is_ended);
            }
        }
        assert_eq!(ended, args.webui_clients);
    }

    #[test]
    fn watch_ended_cards_beyond_the_card_count_makes_every_card_ended() {
        let args = args_with(&["--watch-cards", "2", "--watch-ended-cards", "5"]);
        let plan = Plan::new(&args);
        for card in 0..2 {
            let session = watched_session(&plan, &args, 0, card);
            assert!(plan.historical.iter().any(|s| s.id == session.id));
        }
    }

    #[test]
    fn a_run_without_warm_up_measures_from_the_first_request() {
        assert!(measures_from_the_first_request(0));
        assert!(!measures_from_the_first_request(30));
    }

    /// The race the restart runs had: a request begun before the window
    /// opens is not measured. So with no warm-up the window must already be
    /// open when the clients start, or their startup batch drops out.
    #[test]
    fn a_request_begun_before_the_window_opens_is_not_measured() {
        let recorder = Recorder::default();
        let early = recorder.begin(target::WATCH_FIRST_FRAME);
        recorder.open_window();
        let late = recorder.begin(target::WATCH_FIRST_FRAME);
        recorder.finish(early, true);
        recorder.finish(late, true);
        let samples = recorder.samples.lock().expect("samples lock");
        assert_eq!(
            samples.get(target::WATCH_FIRST_FRAME).map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn a_timed_out_request_is_timed_and_counted_apart_from_errors() {
        let recorder = Recorder::default();
        recorder.open_window();
        let slow = recorder.begin(target::LIST_SIDEBAR);
        recorder.finish_timed_out(slow);
        let failed = recorder.begin(target::LIST_SIDEBAR);
        recorder.finish(failed, false);
        recorder.close_window();
        assert_eq!(
            recorder.samples.lock().unwrap().get(target::LIST_SIDEBAR).map(Vec::len),
            Some(2),
            "both are timed"
        );
        assert_eq!(
            recorder.timed_out.lock().unwrap().get(target::LIST_SIDEBAR),
            Some(&1)
        );
        assert_eq!(
            recorder.errors.lock().unwrap().get(target::LIST_SIDEBAR),
            Some(&1)
        );
        assert_eq!(recorder.measured_inflight(), 0);
    }

    #[test]
    fn a_failed_request_is_counted_by_its_cause() {
        let recorder = Recorder::default();
        recorder.open_window();
        let refused = recorder.begin(target::ACCOUNT_LIMITS);
        recorder.finish_failed(refused, "401".to_string());
        let refused_again = recorder.begin(target::ACCOUNT_LIMITS);
        recorder.finish_failed(refused_again, "401".to_string());
        let dropped = recorder.begin(target::ACCOUNT_LIMITS);
        recorder.finish_failed(dropped, "connection".to_string());
        let slow = recorder.begin(target::ACCOUNT_LIMITS);
        recorder.finish_timed_out(slow);
        recorder.close_window();
        assert_eq!(
            recorder.errors.lock().unwrap().get(target::ACCOUNT_LIMITS),
            Some(&3)
        );
        let by_status = recorder.errors_by_status.lock().unwrap();
        let causes = by_status.get(target::ACCOUNT_LIMITS).expect("causes");
        assert_eq!(causes.get("401"), Some(&2));
        assert_eq!(causes.get("connection"), Some(&1));
        assert_eq!(causes.len(), 2, "a timeout is not a failure cause");
    }

    #[test]
    fn a_fresh_session_keeps_its_device_and_has_no_seeded_history() {
        let seeded = SessionSpec {
            id: "hpb-a-000003".to_string(),
            device: "hpb-device-03".to_string(),
            seed_bytes: 123_456,
        };
        let fresh = fresh_session_spec(&seeded, 1_795_000_000);
        assert_eq!(fresh.id, "hpb-a-000003-fresh-1795000000");
        assert_eq!(fresh.device, seeded.device);
        assert_eq!(fresh.seed_bytes, 0);
        assert_ne!(fresh_session_spec(&seeded, 1_795_000_001).id, fresh.id);
    }

    #[test]
    fn ra_m11_waits_a_jittered_period_after_a_success() {
        let mut rng = Prng::fork(7, 1);
        let mut backoff = RaM11Backoff::default();
        let waits: Vec<f64> = (0..200)
            .map(|_| backoff.next_wait(PollOutcome::Success, &mut rng).as_secs_f64())
            .collect();
        assert!(waits.iter().all(|w| (24.0..=36.0).contains(w)), "{waits:?}");
        let distinct = waits
            .iter()
            .map(|w| (w * 1000.0) as u64)
            .collect::<std::collections::BTreeSet<_>>();
        assert!(
            distinct.len() > 150,
            "redrawn every time, not one fixed offset"
        );
    }

    #[test]
    fn ra_m11_backs_off_30_60_120_and_a_success_resets_the_step() {
        let mut rng = Prng::fork(7, 2);
        let mut backoff = RaM11Backoff::default();
        let mut steps = Vec::new();
        for _ in 0..5 {
            steps.push(backoff.step_secs);
            let wait = backoff.next_wait(PollOutcome::Retryable(None), &mut rng).as_secs_f64();
            assert!((24.0..=120.0).contains(&wait), "{wait}");
        }
        assert_eq!(steps, vec![30.0, 60.0, 120.0, 120.0, 120.0]);
        backoff.next_wait(PollOutcome::Success, &mut rng);
        assert_eq!(backoff.step_secs, 30.0);
    }

    #[test]
    fn ra_m11_honours_retry_after_up_to_600_s() {
        let mut rng = Prng::fork(7, 3);
        let mut backoff = RaM11Backoff::default();
        let wait = backoff.next_wait(PollOutcome::Retryable(Some(90)), &mut rng).as_secs_f64();
        assert!(
            (90.0..=120.0).contains(&wait),
            "Retry-After + U[0, 30]: {wait}"
        );
        let wait = backoff.next_wait(PollOutcome::Refused(Some(5_000)), &mut rng).as_secs_f64();
        assert_eq!(wait, 600.0, "capped");
        let step = backoff.step_secs;
        backoff.next_wait(PollOutcome::Refused(None), &mut rng);
        assert_eq!(backoff.step_secs, step, "another 4xx leaves the step alone");
    }

    #[test]
    fn only_account_limits_paths_take_the_data_credential() {
        for path in [
            "/account-limits",
            "/account-limits/events",
            "/account-limits?x=1",
        ] {
            assert!(is_data_endpoint(path), "{path}");
        }
        for path in [
            "/account-limitsx",
            "/sessions",
            "/inbox",
            "/sessions/a/account-limits",
        ] {
            assert!(!is_data_endpoint(path), "{path}");
        }
    }

    #[test]
    fn requests_are_measured_by_their_start_inside_the_window() {
        let recorder = Recorder::default();
        // Started before the window: never measured, even if it ends inside.
        let before = recorder.begin(target::INBOX);
        recorder.open_window();
        recorder.finish(before, true);
        // Started inside, ends after the window closed: measured.
        let slow = recorder.begin(target::INBOX);
        // Started inside and never ends: incomplete.
        let _stuck = recorder.begin(target::LIST_SIDEBAR);
        recorder.close_window();
        recorder.finish(slow, false);
        // Started after the window: not measured.
        let after = recorder.begin(target::INBOX);
        recorder.finish(after, true);
        assert_eq!(recorder.measured_inflight(), 1);
        recorder.record_incomplete();

        let samples = recorder.samples.lock().unwrap();
        assert_eq!(samples.get(target::INBOX).map(Vec::len), Some(1));
        assert_eq!(samples.get(target::LIST_SIDEBAR).map(Vec::len), Some(1));
        assert_eq!(recorder.errors.lock().unwrap().get(target::INBOX), Some(&1));
        assert_eq!(
            recorder.incomplete.lock().unwrap().get(target::LIST_SIDEBAR),
            Some(&1)
        );
        assert_eq!(recorder.measured_inflight(), 0);
    }

    #[test]
    fn markers_are_found_in_an_sse_event() {
        let event = b"id: 7\ndata: {\"message\":\"hpb:1700000000000000000 cargo\"}\n\n";
        assert_eq!(markers(event), vec![1_700_000_000_000_000_000]);
    }

    #[test]
    fn sse_event_end_handles_both_line_endings() {
        assert_eq!(find_event_end(b"data: a\n\nrest"), Some(9));
        assert_eq!(find_event_end(b"data: a\r\n\r\n"), Some(11));
        assert_eq!(find_event_end(b"data: a\n"), None);
    }

    #[test]
    fn a_batch_ends_with_its_last_sequence_number_on_an_agent_event() {
        let mut cursor = SessionCursor {
            next_seq: 10,
            pty_offset: 0,
        };
        let mut rng = Prng::new(3);
        let batch = make_batch(&mut cursor, &mut rng, 20_000, true);
        assert_eq!(batch.last_seq, cursor.next_seq - 1);
        assert_eq!(batch.last_seq - 10 + 1, batch.frame_count as u64);
        // Walk the frames: the last is an agent event carrying last_seq.
        let mut i = 0;
        let mut last = None;
        while i < batch.bytes.len() {
            let len = u32::from_le_bytes(batch.bytes[i..i + 4].try_into().unwrap()) as usize;
            let (record, _) = Record::parse_from_bytes(&batch.bytes[i + 4..i + 4 + len]).unwrap();
            last = Some(record);
            i += 4 + len;
        }
        match last {
            Some(Record::AgentEvent(event)) => {
                assert_eq!(u64::from(event.event_idx), batch.last_seq)
            }
            other => panic!("the last frame is not an agent event: {other:?}"),
        }
    }

    #[test]
    fn a_daemon_shaped_batch_holds_only_agent_events_numbered_without_gaps() {
        let mut cursor = SessionCursor {
            next_seq: 1,
            pty_offset: 0,
        };
        let mut rng = Prng::new(4);
        let batch = make_batch(&mut cursor, &mut rng, 20_000, false);
        assert_eq!(batch.last_seq, batch.frame_count as u64);
        let mut i = 0;
        let mut expected = 1u64;
        while i < batch.bytes.len() {
            let len = u32::from_le_bytes(batch.bytes[i..i + 4].try_into().unwrap()) as usize;
            let (record, _) = Record::parse_from_bytes(&batch.bytes[i + 4..i + 4 + len]).unwrap();
            match record {
                Record::AgentEvent(event) => assert_eq!(u64::from(event.event_idx), expected),
                other => panic!("a daemon upload holds only agent events, not {other:?}"),
            }
            expected += 1;
            i += 4 + len;
        }
        assert_eq!(expected - 1, batch.last_seq);
    }
}
