// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The remote proxy's limit-observation outbox, sink (c)'s delivery to the
//! hub (`specs/Account-Limits-Dashboard.md` AL17 sink (c), "Delivery to the
//! hub (LSM8-D14)"; milestone LSM8 D14).
//!
//! The properties under test are the outbox's: what it keeps of each window
//! instance (coalescing), when it posts (cadence, early flushes and their rate
//! limit), how it waits after a failed post, what it drops when full and how
//! it counts that, and what it keeps across a restart and a `SIGTERM`.
//!
//! - **T1** a 2-second hub at 7,000 exchanges an hour: no drop, the loss
//!   detector (`ah_credentials::unspent_loss::detect_windows`) reads the same
//!   windows from the delivered readings as from every reading (including an
//!   advanced reset and a `u_end` exactly [`READING_FRESHNESS_MS`] before the
//!   end), at most 300 posts, none over 500 observations or 1 MiB, and every
//!   limited flip and reset change at the hub within 2 seconds.
//! - **T2** a stalled hub: the pending set stays within its bounds, plain
//!   readings are dropped before transitions, counted by reason.
//! - **T3** the real hub: a restart posts the kept set first; a re-post of
//!   numbers the hub committed (same ids) is acknowledged, not `409`;
//!   coalescing gaps in `local_seq` are accepted; every observation is stored
//!   once.
//! - **T4** the wait after failed posts doubles from 1 s to 30 s and an
//!   answered post resets it.
//! - **T5** bindings (EWS10) still reach the hub, within 2 s; a burst of 300
//!   costs at most one early post per 2 s and the newest per account arrives.
//! - The `SIGTERM` drain: one flush within 5 s, the rest kept in the file
//!   (mode `0600`).
//!
//! # Mocks
//!
//! - **Scripted hubs (`TimedHub`, `StalledHub`, `ScriptedHub`)** stand in
//!   for the Agent Harbor server behind the `IngestPoster` seam that
//!   `ServerClient` implements in production, in T1, T2, T4, T5 and the drain
//!   test. They are justified because those properties are about *time* and
//!   *failure*: an hour of traffic against a hub that takes exactly 2 s per
//!   post, a hub that never answers, a hub that answers `503` eight times and
//!   then `200`, measured on tokio's paused clock. A real server cannot be
//!   made to answer on such a schedule, and its real-time limits would fire
//!   under a paused clock. They answer as the real route does: the
//!   acknowledgement is the batch's last `local_seq` and names the members
//!   stored. The real route is used in T3.
//! - **T3 uses the real server** (`RestHarness`, real database, owner API
//!   key, a service token minted over HTTP with `account-limits:write`) and
//!   the real `ServerClient`. One fault is injected by a pass-through poster
//!   (`FaultyPoster`) around the real client: it forwards the first post and
//!   reports a transport failure (the hub committed it, the answer was lost),
//!   and it swallows the next ones unforwarded (the hub never saw them),
//!   which is what a post that times out does in either case; a real timeout
//!   cannot be placed on one chosen post of a live server.
//! - Nothing else: the store file of the bindings is written by the
//!   production writer to a real temporary directory, and the backlog file
//!   by the outbox itself.
//!
//! Every account name here is synthetic (`account-01` …).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    LatestBinding, LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind,
    WindowObservation, WindowStatus, WindowValues,
};
use ah_credentials::account_bindings::record_account_binding;
use ah_credentials::unspent_loss::{
    EndedWindow, FixedClock, LimitObservation, NoStandingSource, Outcome, READING_FRESHNESS_MS,
    RESET_TOLERANCE_MS, WindowClass, WindowHistory, detect_windows,
};
use ah_rest_api_contract::{
    AccountLimitObservationUpload, AccountLimitObservationsAck, AccountLimitObservationsBatch,
};
use futures::future::BoxFuture;
use llm_api_proxy::account_limits::{
    AccountLimitSink as _, IngestAnswer, IngestPoster, observation_upload,
};
use llm_api_proxy::remote::limit_outbox::{
    LIMIT_OBSERVATION_BACKLOG_FILE, LimitObservationOutbox, LimitOutboxConfig, OutboxBounds,
};
use llm_api_proxy::remote::{RetryPolicy, ServerClient, ServiceToken};
use tokio::time::Instant;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-limit-observation-outbox");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The most posts any scripted hub takes: an outbox that loops fails here,
/// not by exhausting memory or hanging the paused clock.
const POSTS_MAX: usize = 20_000;

/// The hub's body limit the outbox must stay under (1 MiB per post).
const POST_BYTES_MAX: usize = 1024 * 1024;

/// The synthetic origin of the simulated observation clock (Unix ms).
const ORIGIN_MS: i64 = 1_800_000_000_000;

const HOUR_MS: i64 = 60 * 60 * 1000;
const MINUTE_MS: i64 = 60 * 1000;

/// One post a scripted hub received: when (on tokio's clock, since the test
/// started) and what.
#[derive(Debug, Clone)]
struct Received {
    at: Duration,
    batch: AccountLimitObservationsBatch,
}

/// The acknowledgement the real route gives a batch it stored.
fn ack_of(batch: &AccountLimitObservationsBatch) -> IngestAnswer {
    IngestAnswer::Acked(AccountLimitObservationsAck {
        acked_through_seq: batch.observations.last().map_or(0, |upload| upload.local_seq),
        clock_skew_ms: 0,
        accepted: batch.carried_members().into_iter().map(str::to_string).collect(),
    })
}

/// A hub that takes `latency` to answer every post, and stores it.
#[derive(Debug)]
struct TimedHub {
    started: Instant,
    latency: Duration,
    received: Mutex<Vec<Received>>,
}

impl TimedHub {
    fn new(latency: Duration) -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            latency,
            received: Mutex::new(Vec::new()),
        })
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().expect("hub").clone()
    }
}

impl IngestPoster for TimedHub {
    fn post<'a>(
        &'a self,
        batch: &'a AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            {
                let mut received = self.received.lock().expect("hub");
                assert!(
                    received.len() < POSTS_MAX,
                    "the outbox does not stop posting"
                );
                received.push(Received {
                    at: self.started.elapsed(),
                    batch: batch.clone(),
                });
            }
            tokio::time::sleep(self.latency).await;
            Ok(ack_of(batch))
        })
    }
}

/// A hub that takes every post and never answers.
#[derive(Debug, Default)]
struct StalledHub {
    posts: Mutex<usize>,
}

impl IngestPoster for StalledHub {
    fn post<'a>(
        &'a self,
        _batch: &'a AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            *self.posts.lock().expect("hub") += 1;
            futures::future::pending().await
        })
    }
}

/// A hub that answers each post with the next scripted answer (`Some(status)`
/// an HTTP status, `None` a stored batch), and stores when the script is out.
#[derive(Debug)]
struct ScriptedHub {
    started: Instant,
    script: Mutex<std::collections::VecDeque<Option<u16>>>,
    received: Mutex<Vec<Received>>,
}

impl ScriptedHub {
    fn new(script: impl IntoIterator<Item = Option<u16>>) -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            script: Mutex::new(script.into_iter().collect()),
            received: Mutex::new(Vec::new()),
        })
    }

    fn push_script(&self, answers: impl IntoIterator<Item = Option<u16>>) {
        self.script.lock().expect("hub").extend(answers);
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().expect("hub").clone()
    }
}

impl IngestPoster for ScriptedHub {
    fn post<'a>(
        &'a self,
        batch: &'a AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            {
                let mut received = self.received.lock().expect("hub");
                assert!(
                    received.len() < POSTS_MAX,
                    "the outbox does not stop posting"
                );
                received.push(Received {
                    at: self.started.elapsed(),
                    batch: batch.clone(),
                });
            }
            match self.script.lock().expect("hub").pop_front() {
                Some(Some(status)) => Ok(IngestAnswer::Status(status)),
                _ => Ok(ack_of(batch)),
            }
        })
    }
}

/// One window reading of `account` (`agent:name`).
struct Reading {
    account: String,
    kind: WindowKind,
    at_ms: i64,
    used_percent: f64,
    reset_at_ms: i64,
    limited: bool,
    seed: u64,
}

fn observation_of(reading: &Reading) -> WindowObservation {
    let agent = reading.account.split_once(':').map_or("claude", |(agent, _)| agent);
    WindowObservation {
        values: WindowValues {
            account_id: reading.account.clone(),
            agent: agent.to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: reading.kind,
            scope: String::new(),
            label: None,
            used_percent: Some(reading.used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: if reading.limited {
                WindowStatus::Limited
            } else {
                WindowStatus::Ok
            },
            reset_at_ms: Some(reading.reset_at_ms),
            window_seconds: None,
            observed_at_ms: reading.at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "proxy:token-fixture".into(),
            observation_id: ObservationId::derived(reading.at_ms, &reading.seed.to_le_bytes()),
        },
        observed_at_raw_ms: reading.at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// The detector's reading of one upload (as the hub's history route gives
/// it back: `WindowHistory::from_hub_history`).
fn detector_reading(upload: &AccountLimitObservationUpload) -> LimitObservation {
    LimitObservation {
        at_ms: upload.observed_at_raw_ms,
        used_ratio: upload.used_percent.map(|percent| percent / 100.0),
        reset_at_ms: upload.reset_at_ms,
        limited: upload.status == "limited",
    }
}

/// The windows the detector reports at `now_ms` over `uploads`, per account
/// and window kind.
fn detect_all(uploads: &[AccountLimitObservationUpload], now_ms: i64) -> Vec<EndedWindow> {
    let mut histories: BTreeMap<(String, String), WindowHistory> = BTreeMap::new();
    let mut seen = HashSet::new();
    for upload in uploads {
        // The hub stores an observation id once.
        if !seen.insert(upload.observation_id.clone()) {
            continue;
        }
        let (agent, account) = upload.account_id.split_once(':').expect("qualified");
        histories
            .entry((upload.account_id.clone(), upload.window_kind.clone()))
            .or_insert_with(|| {
                WindowHistory::new(agent, account, WindowClass::of_kind(&upload.window_kind))
            })
            .readings
            .push(detector_reading(upload));
    }
    let clock = FixedClock::new(now_ms);
    histories
        .values()
        .flat_map(|history| {
            detect_windows(history, &NoStandingSource, &clock).expect("valid readings")
        })
        .collect()
}

/// A small deterministic generator (an LCG), so the stream is the same on
/// every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

const T1_ACCOUNTS: usize = 22;
/// Account 5: its 5-hour window is limited from minute 20 to minute 30.
const LIMITED_5H: usize = 5;
/// Account 6: its weekly window is limited from minute 40 to minute 45.
const LIMITED_WEEKLY: usize = 6;
/// Account 7: its 5-hour reset advances at minute 25, before it is reached.
const ADVANCED: usize = 7;
/// Account 8: no exchange after minute 10; its weekly reset is exactly
/// [`READING_FRESHNESS_MS`] after its last reading.
const FRESHNESS_EDGE: usize = 8;

fn t1_account(index: usize) -> String {
    format!("claude:account-{:02}", index + 1)
}

/// One exchange: when (ms since the start) and its two readings.
struct Exchange {
    at_ms: i64,
    readings: Vec<Reading>,
}

/// An hour at 7,000 exchanges an hour over [`T1_ACCOUNTS`] accounts, two
/// windows each, with resets inside the hour (accounts 1-4's 5-hour windows),
/// limited flips, an advanced reset and the freshness edge.
fn t1_stream() -> Vec<Exchange> {
    let mut rng = Lcg(0x05ee_dd14);
    let spacing_ms = HOUR_MS / 7_000;
    let mut exchanges = Vec::new();
    for k in 0..7_000_i64 {
        let t = k * spacing_ms;
        let mut index = (rng.next() % T1_ACCOUNTS as u64) as usize;
        if index == FRESHNESS_EDGE && t > 10 * MINUTE_MS {
            index = (index + 1) % T1_ACCOUNTS;
        }
        let at_ms = ORIGIN_MS + t;
        // 5-hour window: the first reset falls 10 + 13 * index minutes in,
        // the next ones 5 hours apart.
        let mut reset_5h = ORIGIN_MS + (10 + 13 * index as i64) * MINUTE_MS;
        while reset_5h <= at_ms {
            reset_5h += 5 * HOUR_MS;
        }
        if index == ADVANCED {
            reset_5h = if t < 25 * MINUTE_MS {
                ORIGIN_MS + 2 * HOUR_MS
            } else {
                ORIGIN_MS + 5 * HOUR_MS
            };
        }
        let used_5h = 100.0 * (1.0 - (reset_5h - at_ms) as f64 / (5 * HOUR_MS) as f64);
        let reset_weekly = ORIGIN_MS + 3 * 24 * HOUR_MS + index as i64 * HOUR_MS;
        let used_weekly = 10.0 + (t as f64 / HOUR_MS as f64) * 5.0 + index as f64;
        let minute = t / MINUTE_MS;
        let account = t1_account(index);
        exchanges.push(Exchange {
            at_ms: t,
            readings: vec![
                Reading {
                    account: account.clone(),
                    kind: WindowKind::Rolling5h,
                    at_ms,
                    used_percent: used_5h.clamp(0.0, 100.0),
                    reset_at_ms: reset_5h,
                    limited: index == LIMITED_5H && (20..30).contains(&minute),
                    seed: (k as u64) << 1,
                },
                Reading {
                    account,
                    kind: WindowKind::Weekly,
                    at_ms,
                    used_percent: used_weekly,
                    reset_at_ms: reset_weekly,
                    limited: index == LIMITED_WEEKLY && (40..45).contains(&minute),
                    seed: ((k as u64) << 1) | 1,
                },
            ],
        });
    }
    // The freshness edge: account 8's weekly reset is exactly six hours
    // after its last reading.
    let last = exchanges
        .iter()
        .flat_map(|exchange| exchange.readings.iter())
        .filter(|reading| {
            reading.account == t1_account(FRESHNESS_EDGE) && reading.kind == WindowKind::Weekly
        })
        .map(|reading| reading.at_ms)
        .max()
        .expect("account 8 has readings");
    for reading in exchanges.iter_mut().flat_map(|exchange| exchange.readings.iter_mut()) {
        if reading.account == t1_account(FRESHNESS_EDGE) && reading.kind == WindowKind::Weekly {
            reading.reset_at_ms = last + READING_FRESHNESS_MS;
        }
    }
    exchanges
}

/// The readings of `stream` that must reach the hub within 2 s: a limited
/// flip (including the first limited reading) and a reset change (including
/// a key's first reading), as observation ids.
fn urgent_ids(stream: &[Exchange]) -> HashMap<String, i64> {
    let mut previous: HashMap<(String, String), (i64, bool)> = HashMap::new();
    let mut urgent = HashMap::new();
    for exchange in stream {
        for reading in &exchange.readings {
            let key = (reading.account.clone(), reading.kind.as_str().to_string());
            let changed = match previous.get(&key) {
                None => true,
                Some((reset, limited)) => {
                    (reading.reset_at_ms - reset).abs() > RESET_TOLERANCE_MS
                        || *limited != reading.limited
                }
            };
            if changed {
                urgent.insert(
                    observation_of(reading).values.observation_id.as_str().to_string(),
                    exchange.at_ms,
                );
            }
            previous.insert(key, (reading.reset_at_ms, reading.limited));
        }
    }
    urgent
}

/// T1. A 2-second hub at 7,000 exchanges an hour drops no limit observation,
/// and the loss detector reads the same windows from what reached the hub as
/// from every reading.
#[tokio::test(start_paused = true)]
async fn test_a_two_second_hub_at_seven_thousand_exchanges_an_hour_drops_no_limit_observation() {
    let mut log = TestLog::new("t1_two_second_hub");
    let hub = TimedHub::new(Duration::from_secs(2));
    let outbox = LimitObservationOutbox::start(hub.clone(), LimitOutboxConfig::new());
    let stream = t1_stream();
    let started = Instant::now();
    let mut every = Vec::new();
    for exchange in &stream {
        tokio::time::sleep_until(started + Duration::from_millis(exchange.at_ms as u64)).await;
        let observations: Vec<WindowObservation> =
            exchange.readings.iter().map(observation_of).collect();
        every.extend(observations.iter().map(|observation| observation_upload(0, observation)));
        outbox.record(observations).await.expect("record never fails");
    }
    // The last plain readings go with the next regular flush.
    tokio::time::sleep(Duration::from_secs(20)).await;

    let received = hub.received();
    let snapshot = outbox.snapshot();
    log.line(format!(
        "posts {} snapshot {snapshot:?} stream {}",
        received.len(),
        every.len()
    ));
    assert_eq!(snapshot.dropped, 0, "nothing is dropped: {snapshot:?}");
    assert_eq!(
        snapshot.buffered, 0,
        "everything was delivered: {snapshot:?}"
    );
    assert!(
        received.len() <= 300,
        "at most ~300 posts in the hour, got {}",
        received.len()
    );
    for post in &received {
        assert!(
            post.batch.observations.len() <= 500,
            "a post over 500 observations"
        );
        let bytes = serde_json::to_vec(&post.batch).expect("encode").len();
        assert!(bytes <= POST_BYTES_MAX, "a post of {bytes} bytes");
        let seqs: Vec<i64> = post.batch.observations.iter().map(|o| o.local_seq).collect();
        assert!(
            seqs.windows(2).all(|pair| pair[0] < pair[1]),
            "local_seq strictly increasing within a post: {seqs:?}"
        );
    }
    let delivered: Vec<AccountLimitObservationUpload> = received
        .iter()
        .flat_map(|post| post.batch.observations.iter().cloned())
        .collect();
    log.line(format!(
        "delivered {} of {} readings",
        delivered.len(),
        every.len()
    ));

    // Every limited flip and reset change reaches the hub within 2 s.
    let mut arrival: HashMap<String, Duration> = HashMap::new();
    for post in &received {
        for upload in &post.batch.observations {
            arrival.entry(upload.observation_id.clone()).or_insert(post.at);
        }
    }
    let urgent = urgent_ids(&stream);
    assert!(
        urgent.len() > T1_ACCOUNTS * 2,
        "the stream has transitions: {}",
        urgent.len()
    );
    for (id, recorded_ms) in &urgent {
        let at = arrival
            .get(id)
            .unwrap_or_else(|| panic!("transition {id} never reached the hub"));
        let late = at.as_millis() as i64 - recorded_ms;
        assert!(
            late <= 2_000,
            "transition {id} reached the hub {late} ms after it was recorded"
        );
    }

    // The detector over the delivered readings equals the detector over
    // every reading, now and once every window has ended.
    let end_ms = ORIGIN_MS + HOUR_MS + 20_000;
    for now_ms in [end_ms, ORIGIN_MS + 30 * 24 * HOUR_MS] {
        let full = detect_all(&every, now_ms);
        let from_hub = detect_all(&delivered, now_ms);
        log.line(format!("at {now_ms}: {} windows ended", full.len()));
        assert_eq!(
            from_hub, full,
            "the detector differs over the delivered readings at {now_ms}"
        );
    }
    // Vacuity guard: the comparison covers an advanced reset, a limited
    // window and the freshness edge.
    let full = detect_all(&every, ORIGIN_MS + 30 * 24 * HOUR_MS);
    let advanced = full
        .iter()
        .find(|window| {
            window.account == "account-08"
                && window.window == WindowClass::Rolling5h
                && window.ended_at_ms < window.reset_at_ms
        })
        .map(|_| ());
    // Account index 7 is `account-08` (one-based names).
    assert!(
        advanced.is_some(),
        "the stream has an advanced reset: {full:?}"
    );
    assert!(
        full.iter().any(|window| window.account == "account-06"
            && window.window == WindowClass::Rolling5h
            && window.outcome == Outcome::Limited),
        "the stream has a limited 5-hour window"
    );
    let edge = full
        .iter()
        .find(|window| window.account == "account-09" && window.window == WindowClass::Weekly)
        .expect("the freshness-edge window ended");
    assert!(
        edge.u_end.is_some(),
        "u_end exactly six hours before the end counts: {edge:?}"
    );
}

/// The observation ids pending in `outbox`, as a set.
fn pending_set(outbox: &LimitObservationOutbox) -> HashSet<String> {
    outbox.pending_ids().into_iter().collect()
}

/// T2. A stalled hub: the pending set stays within its bounds, every reset
/// and limited entry is kept while a plain one can go, and drops are counted
/// by reason.
#[tokio::test(start_paused = true)]
async fn test_a_stalled_hub_keeps_every_reset_and_limited_entry() {
    let mut log = TestLog::new("t2_stalled_hub");
    let hub = Arc::new(StalledHub::default());
    let mut config = LimitOutboxConfig::new();
    config.bounds = OutboxBounds {
        max_items: 40,
        max_bytes: 4 * 1024 * 1024,
    };
    let outbox = LimitObservationOutbox::start(hub.clone(), config);
    let mut seed = 0u64;
    let mut reading = |account: usize, at_min: i64, reset_min: i64, used: f64, limited: bool| {
        seed += 1;
        observation_of(&Reading {
            account: format!("claude:account-{account:02}"),
            kind: WindowKind::Rolling5h,
            at_ms: ORIGIN_MS + at_min * MINUTE_MS,
            used_percent: used,
            reset_at_ms: ORIGIN_MS + reset_min * MINUTE_MS,
            limited,
            seed,
        })
    };

    // Phase 0, coalescing: 4 accounts, 2,000 readings each in one instance
    // apiece. Each instance keeps its first and its newest reading.
    for n in 0..2_000 {
        let at = n / 100;
        let batch = (1..=4).map(|account| reading(account, at, 300, n as f64 / 40.0, false));
        outbox.record(batch.collect()).await.expect("record");
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    let snapshot = outbox.snapshot();
    log.line(format!("after phase 0: {snapshot:?}"));
    assert_eq!(
        snapshot.buffered, 8,
        "first and newest of 4 instances: {snapshot:?}"
    );
    assert_eq!(snapshot.dropped, 0);

    // Phase 1: 30 more accounts, each a first reading (a transition) and a
    // plain one. With phase 0's 4 transitions that is 34 transitions and 34
    // plain readings against a bound of 40: the 28 dropped are plain.
    let mut transitions = Vec::new();
    for account in 11..=40 {
        let first = reading(account, 30, 1_000, 1.0, false);
        transitions.push(first.values.observation_id.as_str().to_string());
        let plain = reading(account, 30, 1_000, 2.0, false);
        outbox.record(vec![first, plain]).await.expect("record");
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    let snapshot = outbox.snapshot();
    let pending = pending_set(&outbox);
    log.line(format!("after phase 1: {snapshot:?}"));
    assert_eq!(snapshot.buffered, 40, "bounded by items: {snapshot:?}");
    for id in &transitions {
        assert!(
            pending.contains(id),
            "a first-of-instance entry was dropped: {snapshot:?}"
        );
    }
    assert_eq!(
        snapshot.dropped_plain, 28,
        "plain readings went first: {snapshot:?}"
    );
    assert_eq!(
        snapshot.dropped_transition, 0,
        "no transition dropped yet: {snapshot:?}"
    );

    // A limited flip is a transition too: a plain reading makes room for it.
    let limited = reading(11, 40, 1_800, 99.0, true);
    let limited_id = limited.values.observation_id.as_str().to_string();
    outbox.record(vec![limited]).await.expect("record");
    tokio::time::sleep(Duration::from_millis(10)).await;
    let snapshot = outbox.snapshot();
    assert!(
        pending_set(&outbox).contains(&limited_id),
        "the limited reading was dropped"
    );
    assert_eq!(snapshot.dropped_plain, 29, "{snapshot:?}");
    assert_eq!(snapshot.dropped_transition, 0, "{snapshot:?}");

    // Phase 2: 40 more transitions than fit with the rest: the last plain
    // readings go, then the transitions, oldest first, counted apart; what
    // stays is exactly the 40 newest.
    let mut newest = HashSet::new();
    for account in 101..=140 {
        let first = reading(account, 50, 2_000, 1.0, false);
        newest.insert(first.values.observation_id.as_str().to_string());
        outbox.record(vec![first]).await.expect("record");
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    let snapshot = outbox.snapshot();
    log.line(format!("after phase 2: {snapshot:?}"));
    assert_eq!(snapshot.buffered, 40, "bounded by items: {snapshot:?}");
    assert_eq!(
        snapshot.dropped_plain, 34,
        "every plain reading went first: {snapshot:?}"
    );
    assert_eq!(
        snapshot.dropped_transition, 35,
        "then the oldest transitions: {snapshot:?}"
    );
    assert_eq!(
        snapshot.dropped,
        snapshot.dropped_plain + snapshot.dropped_transition,
        "the total is the sum over reasons"
    );
    assert_eq!(
        pending_set(&outbox),
        newest,
        "the newest 40 transitions are kept"
    );

    // The byte bound holds too.
    let mut config = LimitOutboxConfig::new();
    config.bounds = OutboxBounds {
        max_items: 10_000,
        max_bytes: 16 * 1024,
    };
    let small = LimitObservationOutbox::start(Arc::new(StalledHub::default()), config);
    for account in 100..400 {
        small
            .record(vec![reading(account, 60, 3_000, 1.0, false)])
            .await
            .expect("record");
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    let ids = small.pending_ids();
    let one = serde_json::to_vec(&observation_upload(
        1_000,
        &reading(100, 60, 3_000, 1.0, false),
    ))
    .expect("encode")
    .len();
    log.line(format!(
        "byte-bounded: {} pending of {one} bytes, {:?}",
        ids.len(),
        small.snapshot()
    ));
    assert!(!ids.is_empty(), "something is kept");
    assert!(
        ids.len() * one <= 16 * 1024 + one,
        "bounded by bytes: {} entries of about {one} bytes",
        ids.len()
    );
    assert!(
        small.snapshot().dropped_transition > 0,
        "the byte bound drops and counts"
    );
    assert!(
        *hub.posts.lock().expect("hub") >= 1,
        "the stalled hub got a post"
    );
}

/// T4. The wait after a failed post doubles from 1 s to 30 s, and an
/// answered post resets it.
#[tokio::test(start_paused = true)]
async fn test_the_sink_backs_off_to_thirty_seconds_and_resets_on_success() {
    let mut log = TestLog::new("t4_back_off");
    let hub = ScriptedHub::new(std::iter::repeat_n(Some(503), 8));
    let outbox = LimitObservationOutbox::start(hub.clone(), LimitOutboxConfig::new());
    let first = observation_of(&Reading {
        account: "claude:account-01".into(),
        kind: WindowKind::Rolling5h,
        at_ms: ORIGIN_MS,
        used_percent: 1.0,
        reset_at_ms: ORIGIN_MS + HOUR_MS,
        limited: false,
        seed: 1,
    });
    outbox.record(vec![first]).await.expect("record");
    // 1 + 2 + 4 + 8 + 16 + 30 + 30 + 30 = 121 s of waits.
    tokio::time::sleep(Duration::from_secs(125)).await;
    let received = hub.received();
    let gaps: Vec<u64> = received
        .windows(2)
        .map(|pair| (pair[1].at - pair[0].at).as_millis() as u64)
        .collect();
    log.line(format!("gaps {gaps:?}"));
    assert_eq!(
        received.len(),
        9,
        "eight failures then the success: {gaps:?}"
    );
    let expected = [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000];
    for (gap, want) in gaps.iter().zip(expected) {
        assert!(
            gap.abs_diff(want) <= 50,
            "the waits double from 1 s to 30 s: {gaps:?}"
        );
    }
    assert_eq!(outbox.snapshot().buffered, 0);

    // After the success, the next failure waits 1 s again.
    hub.push_script([Some(503)]);
    let second = observation_of(&Reading {
        account: "claude:account-02".into(),
        kind: WindowKind::Rolling5h,
        at_ms: ORIGIN_MS + 1,
        used_percent: 1.0,
        reset_at_ms: ORIGIN_MS + HOUR_MS,
        limited: false,
        seed: 2,
    });
    outbox.record(vec![second]).await.expect("record");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let received = hub.received();
    let tail: Vec<u64> = received[9..]
        .windows(2)
        .map(|pair| (pair[1].at - pair[0].at).as_millis() as u64)
        .collect();
    log.line(format!("after the reset: {tail:?}"));
    assert_eq!(tail.len(), 1, "one failure, then the success");
    assert!(
        tail[0].abs_diff(1_000) <= 50,
        "the wait starts at 1 s again: {tail:?}"
    );
}

fn binding(reason: &str, at_ms: i64) -> LatestBinding {
    LatestBinding {
        reason: reason.to_string(),
        reset_ordering_decided: true,
        at_ms,
    }
}

/// T5. A recorded binding reaches the hub within 2 s through the outbox
/// (EWS10 kept), and an acknowledged one is not sent again.
#[tokio::test(start_paused = true)]
async fn test_bindings_still_reach_the_hub_through_the_outbox() {
    let mut log = TestLog::new("t5_bindings");
    let store = tempfile::tempdir().expect("store");
    let hub = ScriptedHub::new([]);
    let mut config = LimitOutboxConfig::new();
    config.binding_store = Some(store.path().to_path_buf());
    let outbox = LimitObservationOutbox::start(hub.clone(), config);
    // Settle the start (a store without records sends nothing).
    tokio::time::sleep(Duration::from_secs(20)).await;
    let before = hub.received().len();

    record_account_binding(store.path(), "claude:account-01", binding("policy", 1_000))
        .await
        .expect("record");
    let recorded = hub.started.elapsed();
    outbox.bindings_recorded().await.expect("bindings recorded");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let received = hub.received();
    log.line(format!(
        "posts {:?}",
        received.iter().map(|r| (r.at, r.batch.bindings.len())).collect::<Vec<_>>()
    ));
    let carrying: Vec<&Received> = received[before..]
        .iter()
        .filter(|post| post.batch.bindings.iter().any(|b| b.account_id == "claude:account-01"))
        .collect();
    assert_eq!(carrying.len(), 1, "the binding went once");
    assert!(
        carrying[0].at - recorded <= Duration::from_secs(2),
        "within 2 s: {:?}",
        carrying[0].at - recorded
    );
    // Acknowledged: not sent again with the next flushes.
    tokio::time::sleep(Duration::from_secs(40)).await;
    let again = hub.received()[before..]
        .iter()
        .filter(|post| post.batch.bindings.iter().any(|b| b.account_id == "claude:account-01"))
        .count();
    assert_eq!(again, 1, "an acknowledged binding is not resent");
}

/// T5, the burst: 300 bindings recorded within 1 s (100 accounts, three
/// each) cost at most one early post per 2 s, and the newest binding of each
/// account reaches the hub.
#[tokio::test(start_paused = true)]
async fn test_a_burst_of_three_hundred_bindings_costs_one_early_post_per_two_seconds() {
    let mut log = TestLog::new("t5_binding_burst");
    let store = tempfile::tempdir().expect("store");
    let hub = ScriptedHub::new([]);
    let mut config = LimitOutboxConfig::new();
    config.binding_store = Some(store.path().to_path_buf());
    let outbox = LimitObservationOutbox::start(hub.clone(), config);
    tokio::time::sleep(Duration::from_secs(20)).await;
    let before = hub.received().len();
    let burst_start = hub.started.elapsed();

    let mut newest = HashMap::new();
    for n in 0..300_i64 {
        let account = format!("codex:account-{:03}", n % 100);
        let at_ms = 10_000 + n;
        record_account_binding(store.path(), &account, binding("load_fallback", at_ms))
            .await
            .expect("record");
        newest.insert(account, at_ms);
        outbox.bindings_recorded().await.expect("bindings recorded");
        tokio::time::sleep(Duration::from_micros(3_333)).await;
    }
    tokio::time::sleep(Duration::from_secs(20)).await;
    let posts: Vec<Received> = hub.received()[before..].to_vec();
    log.line(format!(
        "posts {:?}",
        posts
            .iter()
            .map(|r| (r.at - burst_start, r.batch.bindings.len()))
            .collect::<Vec<_>>()
    ));
    // At most one early post in any 2 s window during the burst.
    let early: Vec<Duration> = posts
        .iter()
        .map(|post| post.at - burst_start)
        .filter(|at| *at <= Duration::from_secs(3))
        .collect();
    for pair in early.windows(2) {
        assert!(
            pair[1] - pair[0] >= Duration::from_millis(1_990),
            "two early posts within 2 s: {early:?}"
        );
    }
    assert!(
        early.len() <= 2,
        "at most one early post per 2 s: {early:?}"
    );
    // The newest of each account arrived, in batches within the cap.
    let mut arrived: HashMap<String, i64> = HashMap::new();
    for post in &posts {
        assert!(post.batch.bindings.len() <= 500);
        assert_eq!(post.batch.repeated_binding_account(), None);
        for upload in &post.batch.bindings {
            let at = arrived.entry(upload.account_id.clone()).or_insert(upload.at_ms);
            *at = (*at).max(upload.at_ms);
        }
    }
    assert_eq!(
        arrived, newest,
        "the newest binding of every account arrived"
    );
}

/// The `SIGTERM` drain: a hub that never answers gets one flush within 5 s
/// and the rest is kept in the backlog file (mode `0600`); a hub that answers
/// takes everything, and the file then holds nothing pending.
#[tokio::test(start_paused = true)]
async fn test_a_shutdown_flushes_once_within_five_seconds_and_keeps_the_rest() {
    let mut log = TestLog::new("shutdown_drain");
    let state = tempfile::tempdir().expect("state");
    let hub = Arc::new(StalledHub::default());
    let mut config = LimitOutboxConfig::new();
    config.state_dir = Some(state.path().to_path_buf());
    let outbox = LimitObservationOutbox::start(hub.clone(), config);
    let readings: Vec<WindowObservation> = (0..5)
        .map(|n| {
            observation_of(&Reading {
                account: format!("claude:account-{n:02}"),
                kind: WindowKind::Weekly,
                at_ms: ORIGIN_MS + n,
                used_percent: 3.0,
                reset_at_ms: ORIGIN_MS + 24 * HOUR_MS,
                limited: false,
                seed: n as u64,
            })
        })
        .collect();
    let ids: HashSet<String> = readings
        .iter()
        .map(|observation| observation.values.observation_id.as_str().to_string())
        .collect();
    outbox.record(readings).await.expect("record");
    let started = Instant::now();
    outbox.shutdown(Duration::from_secs(5)).await;
    let took = started.elapsed();
    log.line(format!("shutdown took {took:?}"));
    assert!(
        took <= Duration::from_millis(5_100),
        "bounded by 5 s: {took:?}"
    );
    let path = state.path().join(LIMIT_OBSERVATION_BACKLOG_FILE);
    let metadata = std::fs::metadata(&path).expect("the backlog file is written");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "mode 0600");
    let text = std::fs::read_to_string(&path).expect("read");
    for id in &ids {
        assert!(
            text.contains(id.as_str()),
            "a pending observation is kept in the file"
        );
    }

    // A restart from the same state directory posts the kept set first.
    let fresh = ScriptedHub::new([]);
    let mut config = LimitOutboxConfig::new();
    config.state_dir = Some(state.path().to_path_buf());
    let restarted = LimitObservationOutbox::start(fresh.clone(), config);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let received = fresh.received();
    let first: HashSet<String> = received
        .first()
        .expect("the kept set is posted at start")
        .batch
        .observations
        .iter()
        .map(|upload| upload.observation_id.clone())
        .collect();
    assert_eq!(first, ids, "the kept set goes first");
    restarted.shutdown(Duration::from_secs(5)).await;
    assert_eq!(restarted.snapshot().buffered, 0);
}

// ---------------------------------------------------------------------------
// T3: the real hub
// ---------------------------------------------------------------------------

/// The real server (see the module documentation).
struct Hub {
    harness: ah_rest_server::test_harness::rest_harness::RestHarness,
    http: reqwest::Client,
    owner_key: String,
}

impl Hub {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: ah_rest_server::config::DeploymentMode::SingleUser,
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..ah_rest_server::config::AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        };
        let harness = ah_rest_server::test_harness::rest_harness::RestHarness::start_with_config(
            Arc::new(ah_rest_server::test_harness::test_controller::TestTaskController::new()),
            config,
        )
        .await;
        Self {
            harness,
            http: reqwest::Client::new(),
            owner_key,
        }
    }

    /// Mint a service token with `account-limits:write`; `(token, token_id)`.
    async fn service_token(&self) -> (String, String) {
        let response = self
            .http
            .post(format!(
                "{}/api/v1/llm-proxy/service-tokens",
                self.harness.rest_url
            ))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&serde_json::json!({"name": "limits-proxy", "scopes": ["account-limits:write"]}))
            .send()
            .await
            .expect("token request");
        assert_eq!(response.status().as_u16(), 201);
        let body: serde_json::Value = response.json().await.expect("JSON");
        (
            body["token"].as_str().expect("token").to_string(),
            body["token_id"].as_str().expect("token_id").to_string(),
        )
    }

    /// `(local_seq, observation id)` of every stored row of `account`'s
    /// 5-hour window from `device`.
    async fn stored(&self, account: &str, device: &str) -> Vec<(i64, String)> {
        ah_local_db::AccountLimitStore::new(self.harness.db.pool())
            .history(
                ah_local_db::DEFAULT_TENANT_ID,
                ah_local_db::WindowKey {
                    account_id: account,
                    window_kind: WindowKind::Rolling5h,
                    scope: "",
                },
                None,
                10_000,
            )
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.observation.values.device_id == device)
            .map(|row| {
                (
                    row.local_seq,
                    row.observation.values.observation_id.as_str().to_string(),
                )
            })
            .collect()
    }
}

/// How the first outbox's posts fail (see the module documentation).
#[derive(Debug)]
struct FaultyPoster {
    inner: ServerClient,
    posts: Mutex<usize>,
}

impl IngestPoster for FaultyPoster {
    fn post<'a>(
        &'a self,
        batch: &'a AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            let n = {
                let mut posts = self.posts.lock().expect("posts");
                *posts += 1;
                *posts
            };
            if n == 1 {
                // The hub commits it; the answer is lost.
                let answer = self.inner.post(batch).await?;
                assert!(
                    matches!(answer, IngestAnswer::Acked(_)),
                    "the hub took it: {answer:?}"
                );
            }
            anyhow::bail!("the post timed out")
        })
    }
}

/// A pass-through recording every answer of the real client.
#[derive(Debug)]
struct Observed {
    inner: ServerClient,
    answers: Mutex<Vec<IngestAnswer>>,
}

impl IngestPoster for Observed {
    fn post<'a>(
        &'a self,
        batch: &'a AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            let answer = self.inner.post(batch).await?;
            self.answers.lock().expect("answers").push(answer.clone());
            Ok(answer)
        })
    }
}

/// T3. A restarted outbox delivers its kept set to the real hub once: the
/// re-post of numbers the hub committed (same ids) is acknowledged, not
/// `409`; the coalescing gaps in `local_seq` are accepted; every observation
/// is stored once.
#[tokio::test]
async fn test_a_restart_delivers_the_backlog_once_to_the_real_hub() {
    let mut log = TestLog::new("t3_real_hub");
    let hub = Hub::start().await;
    let (token, token_id) = hub.service_token().await;
    let device = format!("proxy:{token_id}");
    let account = "claude:account-01";
    let client = || {
        ServerClient::without_connection_reuse(
            &hub.harness.rest_url,
            ServiceToken::new(&token).expect("service token"),
            None,
            Duration::from_secs(10),
        )
        .expect("server client")
    };
    let state = tempfile::tempdir().expect("state");
    let fast_retry = RetryPolicy {
        first_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(100),
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let reset_ms = now_ms + 2 * HOUR_MS;
    let mut seed = 0u64;
    let mut reading = |offset_ms: i64, used: f64, reset: i64| {
        seed += 1;
        observation_of(&Reading {
            account: account.into(),
            kind: WindowKind::Rolling5h,
            at_ms: now_ms - 60_000 + offset_ms,
            used_percent: used,
            reset_at_ms: reset,
            limited: false,
            seed,
        })
    };
    let id =
        |observation: &WindowObservation| observation.values.observation_id.as_str().to_string();

    // The first process: its first post is committed but unanswered, the
    // next ones never reach the hub; then SIGTERM.
    let faulty = Arc::new(FaultyPoster {
        inner: client(),
        posts: Mutex::new(0),
    });
    let mut config = LimitOutboxConfig::new();
    config.state_dir = Some(state.path().to_path_buf());
    config.retry = fast_retry;
    let first = LimitObservationOutbox::start(faulty.clone(), config);
    let a = reading(0, 10.0, reset_ms);
    let committed = id(&a);
    first.record(vec![a]).await.expect("record");
    let deadline = Instant::now() + Duration::from_secs(10);
    while *faulty.posts.lock().expect("posts") < 1 {
        assert!(Instant::now() < deadline, "the first post was never made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A reset change: a transition, kept with the committed one.
    let b = reading(1_000, 1.0, reset_ms + 5 * HOUR_MS);
    let unseen = id(&b);
    first.record(vec![b]).await.expect("record");
    tokio::time::sleep(Duration::from_millis(500)).await;
    first.shutdown(Duration::from_secs(5)).await;
    let after_first = hub.stored(account, &device).await;
    log.line(format!("stored after the first process: {after_first:?}"));
    assert_eq!(
        after_first.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(),
        vec![committed.clone()],
        "only the committed post reached the hub"
    );

    // The restarted process: the kept set goes first.
    let observed = Arc::new(Observed {
        inner: client(),
        answers: Mutex::new(Vec::new()),
    });
    let mut config = LimitOutboxConfig::new();
    config.state_dir = Some(state.path().to_path_buf());
    config.retry = fast_retry;
    let second = LimitObservationOutbox::start(observed.clone(), config);
    let deadline = Instant::now() + Duration::from_secs(20);
    while second.snapshot().buffered > 0 || observed.answers.lock().expect("answers").is_empty() {
        assert!(
            Instant::now() < deadline,
            "the kept set was never delivered"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Coalescing leaves a gap: c2 is replaced by c3 before the flush.
    let c1 = reading(2_000, 20.0, reset_ms + 10 * HOUR_MS);
    let c2 = reading(2_100, 21.0, reset_ms + 10 * HOUR_MS);
    let c3 = reading(2_200, 22.0, reset_ms + 10 * HOUR_MS);
    let (c1_id, c2_id, c3_id) = (id(&c1), id(&c2), id(&c3));
    second.record(vec![c1, c2, c3]).await.expect("record");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let stored = hub.stored(account, &device).await;
        if stored.iter().any(|(_, stored)| *stored == c3_id) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the gapped batch was never stored: {stored:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    second.shutdown(Duration::from_secs(5)).await;

    let answers = observed.answers.lock().expect("answers").clone();
    log.line(format!("answers of the restarted process: {answers:?}"));
    assert!(
        answers.iter().all(|answer| matches!(answer, IngestAnswer::Acked(_))),
        "a replay of committed numbers is an acknowledgement, and gaps are accepted: {answers:?}"
    );
    let stored = hub.stored(account, &device).await;
    log.line(format!("stored at the end: {stored:?}"));
    let ids: Vec<&String> = stored.iter().map(|(_, id)| id).collect();
    for expected in [&committed, &unseen, &c1_id, &c3_id] {
        assert_eq!(
            ids.iter().filter(|stored| **stored == expected).count(),
            1,
            "{expected} stored once: {stored:?}"
        );
    }
    assert!(!ids.contains(&&c2_id), "the coalesced reading is not sent");
    let seq_of = |wanted: &str| stored.iter().find(|(_, id)| id == wanted).map(|(seq, _)| *seq);
    let (c1_seq, c3_seq) = (seq_of(&c1_id).expect("c1"), seq_of(&c3_id).expect("c3"));
    assert!(
        c3_seq > c1_seq + 1,
        "non-contiguous local_seq accepted: {c1_seq} {c3_seq}"
    );
    assert!(
        seq_of(&unseen).expect("b") < c1_seq,
        "the kept set is numbered before the new readings"
    );
}
