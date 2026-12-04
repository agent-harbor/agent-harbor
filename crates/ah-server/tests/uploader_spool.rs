// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `--remote-server` uploader's upload spool across a hub stop (FHA-M5,
//! plan `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`; issue
//! `2026-12-02-the-recording-uploader-holds-a-hub-outage-in-memory-and-a-daemon-restart-drops-the-unacked-tail`;
//! `ah_server::upload_spool`).
//!
//! * a daemon restarted during a hub stop as long as the cutover window loses
//!   no frame and sends none twice;
//! * a long outage keeps the queue in memory under its bound;
//! * a full spool fails visibly, and the upload goes on from memory;
//! * a full spool and a full queue drop the newest frames, visibly and
//!   within the bound, and no batch spans the gap;
//! * a torn last spool entry (a crash during its write) is dropped, and the
//!   entries before it are sent;
//! * a session under a third-party grant puts none of its frames on disk,
//!   and its queue, which has no spool behind it, keeps the same bound.
//!
//! Only the hub is a stand-in: an in-process `recording/append` that answers
//! `503` while "stopped" (as a hub behind its proxy does during a cutover),
//! and otherwise keeps every frame it is sent, in arrival order, without
//! dropping repeats, so a frame sent twice shows. It reads each frame's own
//! number (the agent event's `event_idx`), so a batch the real hub would
//! refuse as non-consecutive shows too. The uploader, its spool and
//! the recordings directory are the real ones. Each test writes its tracing
//! output to its own log file and prints the path only on failure.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_server::uploader::{AhrUploader, EncodedFrame, SpoolConfig, upload_dropped, upload_stopped};
use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-uploader-spool-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            _guard: guard,
        }
    }

    fn lines_with(&self, needle: &str) -> usize {
        std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(needle))
            .count()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The stand-in hub.
#[derive(Clone, Default)]
struct Hub {
    /// While set, every append is answered `503`.
    stopped: Arc<AtomicBool>,
    /// Per session, every frame's sequence number, in arrival order.
    received: Arc<Mutex<BTreeMap<String, Vec<u64>>>>,
    /// Per session, each accepted batch's frame numbers.
    batches: Arc<Mutex<BTreeMap<String, Vec<Vec<u64>>>>>,
    /// Appends answered `503`.
    refused: Arc<AtomicUsize>,
}

impl Hub {
    fn received(&self, session: &str) -> Vec<u64> {
        self.received.lock().unwrap().get(session).cloned().unwrap_or_default()
    }

    fn batches(&self, session: &str) -> Vec<Vec<u64>> {
        self.batches.lock().unwrap().get(session).cloned().unwrap_or_default()
    }
}

/// The agent events' own numbers in an append body (length-prefixed records,
/// as `recording/append` takes them).
fn frame_numbers(body: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 <= body.len() {
        let len = u32::from_le_bytes(body[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        let (record, _) = Record::parse_from_bytes(&body[at..at + len]).expect("a record");
        at += len;
        if let Record::AgentEvent(event) = record {
            out.push(u64::from(event.event_idx));
        }
    }
    out
}

async fn append(
    State(hub): State<Hub>,
    UrlPath(session): UrlPath<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if hub.stopped.load(Ordering::SeqCst) {
        hub.refused.fetch_add(1, Ordering::SeqCst);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let number = |name: &str| -> u64 {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let last = number("X-AH-Last-Event-Seq");
    let frames = number("X-AH-Frame-Count");
    let numbers = frame_numbers(&body);
    // What the real hub infers and checks (`persist_frames`): the batch's
    // frames are numbered consecutively up to its last one.
    if numbers != ((last + 1 - frames)..=last).collect::<Vec<u64>>() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    hub.received
        .lock()
        .unwrap()
        .entry(session.clone())
        .or_default()
        .extend(&numbers);
    hub.batches.lock().unwrap().entry(session).or_default().push(numbers);
    axum::Json(serde_json::json!({ "acknowledged_seq": last })).into_response()
}

async fn spawn_hub() -> (String, Hub) {
    let hub = Hub::default();
    let app = Router::new()
        .route("/api/v1/sessions/:id/recording/append", post(append))
        .with_state(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the hub");
    let addr = listener.local_addr().expect("the hub's address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), hub)
}

fn frame(seq: u64) -> EncodedFrame {
    frame_with(seq, format!("event-{seq}").into_bytes())
}

fn frame_with(seq: u64, payload: Vec<u8>) -> EncodedFrame {
    let record = Record::AgentEvent(RecAgentEvent::new(
        seq,
        seq as u32,
        EVENT_TAG_AGENT_MESSAGE,
        payload,
    ));
    EncodedFrame::from_record(seq, &record).expect("encode a frame")
}

fn uploader(url: &str, recordings: &Path, spool: Option<SpoolConfig>) -> AhrUploader {
    let client = RestClient::from_url(url, AuthConfig::default()).expect("a REST client");
    AhrUploader::with_client(client, recordings.to_path_buf())
        .with_cutover_buffer(Duration::from_secs(2))
        .with_spool(spool)
}

async fn wait_until(what: &str, deadline: Duration, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + deadline;
    while !done() {
        assert!(
            Instant::now() < until,
            "{what} did not happen within {deadline:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The spool segment files in a session's recording directory.
fn spool_files(recordings: &Path, session: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(recordings.join(session)) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("events.ahr.upload."))
        })
        .collect();
    files.sort();
    files
}

/// A daemon restarted while the hub is stopped, for a stop as long as the
/// cutover window: the frames the first daemon could not send are sent by the
/// second one from the spool, with nobody re-enqueuing them (the session's
/// recorder does not reconnect), and the hub receives every frame exactly
/// once, in order. The acknowledged segments are deleted.
#[tokio::test(flavor = "current_thread")]
async fn a_daemon_restarted_during_a_hub_stop_as_long_as_the_window_loses_and_duplicates_nothing() {
    let _log = TestLog::new("restart-during-stop");
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub().await;
    let session = "spool-restart";
    let window = Duration::from_secs(2);
    let stop_began;

    {
        let first = uploader(&url, recordings.path(), Some(SpoolConfig::default()));
        for seq in 1..=5 {
            first.enqueue(session, frame(seq));
        }
        let h = hub.clone();
        wait_until(
            "the first frames reaching the hub",
            Duration::from_secs(20),
            || h.received(session).len() == 5,
        )
        .await;
        // The hub stops; the session goes on recording.
        hub.stopped.store(true, Ordering::SeqCst);
        stop_began = Instant::now();
        for seq in 6..=20 {
            first.enqueue(session, frame(seq));
        }
        let h = hub.clone();
        wait_until("the stopped hub refusing", Duration::from_secs(20), || {
            h.refused.load(Ordering::SeqCst) >= 1
        })
        .await;
        // The daemon restarts during the stop.
        first.stop().await;
    }
    assert!(
        !spool_files(recordings.path(), session).is_empty(),
        "the tail is spooled"
    );

    let second = uploader(&url, recordings.path(), Some(SpoolConfig::default()));
    assert_eq!(
        second.resume_spooled_sessions().await,
        1,
        "the startup scan finds the session"
    );
    // The stop lasts the whole cutover window before the hub is back.
    let left = window.saturating_sub(stop_began.elapsed());
    tokio::time::sleep(left + Duration::from_millis(200)).await;
    hub.stopped.store(false, Ordering::SeqCst);

    let h = hub.clone();
    wait_until(
        "every frame reaching the hub",
        Duration::from_secs(60),
        || h.received(session).len() >= 20,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        hub.received(session),
        (1..=20).collect::<Vec<u64>>(),
        "each frame once, in order"
    );
    let r = recordings.path().to_path_buf();
    wait_until(
        "the acknowledged segments being deleted",
        Duration::from_secs(10),
        || spool_files(&r, session).is_empty(),
    )
    .await;
    second.stop().await;
}

/// While the hub is away the queue in memory stays under its bound however
/// long the outage: the rest waits in the spool and is read back as the queue
/// drains, so every frame still reaches the hub once, in order.
#[tokio::test(flavor = "current_thread")]
async fn a_long_outage_keeps_the_upload_queue_under_its_bound() {
    let _log = TestLog::new("bounded-queue");
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub().await;
    hub.stopped.store(true, Ordering::SeqCst);
    let session = "spool-bounded";
    let bound = 64;
    let up = uploader(
        &url,
        recordings.path(),
        Some(SpoolConfig {
            max_pending_frames: bound,
            ..SpoolConfig::default()
        }),
    );
    let total = 10_000u64;
    let mut most = 0;
    for seq in 1..=total {
        up.enqueue(session, frame(seq));
        if seq % 500 == 0 {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
            most = most.max(up.pending_len_for_tests(session).await);
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    most = most.max(up.pending_len_for_tests(session).await);
    assert!(most > 0, "frames were queued");
    assert!(
        most <= bound,
        "at most {bound} frames in memory; saw {most}"
    );
    assert_eq!(
        up.observed_seq(session).await,
        total,
        "every frame is accounted for"
    );

    hub.stopped.store(false, Ordering::SeqCst);
    let h = hub.clone();
    wait_until(
        "every frame reaching the hub",
        Duration::from_secs(120),
        || h.received(session).len() >= total as usize,
    )
    .await;
    assert_eq!(hub.received(session), (1..=total).collect::<Vec<u64>>());
    assert!(up.pending_len_for_tests(session).await <= bound);
    up.stop().await;
}

/// A spool that cannot take more (here its size limit; a full disk alike)
/// fails visibly, an error log once, and never silently: the frames it holds
/// and the ones after it still reach the hub, once each and in order, from
/// memory.
#[tokio::test(flavor = "current_thread")]
async fn a_full_spool_fails_visibly_and_the_upload_goes_on_from_memory() {
    let log = TestLog::new("full-spool");
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub().await;
    hub.stopped.store(true, Ordering::SeqCst);
    let session = "spool-full";
    let up = uploader(
        &url,
        recordings.path(),
        Some(SpoolConfig {
            // The spool takes about ten frames; the queue has room for all.
            max_spool_bytes: 10 * (16 + frame(10).record_bytes.len() as u64),
            ..SpoolConfig::default()
        }),
    );
    for seq in 1..=30 {
        up.enqueue(session, frame(seq));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        log.lines_with("upload spool cannot be written"),
        1,
        "the full spool is logged, once"
    );
    hub.stopped.store(false, Ordering::SeqCst);
    let h = hub.clone();
    wait_until(
        "every frame reaching the hub",
        Duration::from_secs(60),
        || h.received(session).len() >= 30,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(hub.received(session), (1..=30).collect::<Vec<u64>>());
    assert!(
        upload_dropped(recordings.path(), session).is_none(),
        "nothing was dropped"
    );
    up.stop().await;
}

/// A full spool AND a queue at its bound: memory stays within the bound, so
/// the newest frames are dropped (the queued ones and those waiting in the
/// spool are kept and sent first, in order). The drop is visible: an error
/// with its count and its first and last numbers, and the running count and
/// ranges in `<events.ahr>.upload-dropped`. No batch spans the gap, so the
/// hub, which numbers a batch from its last frame, takes every batch.
#[tokio::test(flavor = "current_thread")]
async fn a_full_spool_and_a_full_memory_queue_are_visible_and_bounded() {
    let log = TestLog::new("full-spool-full-queue");
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub().await;
    hub.stopped.store(true, Ordering::SeqCst);
    let session = "spool-full-queue-full";
    let bound = 8;
    let up = uploader(
        &url,
        recordings.path(),
        Some(SpoolConfig {
            max_pending_frames: bound,
            // About twelve frames: the queue's eight and four waiting.
            max_spool_bytes: 12 * (16 + frame(10).record_bytes.len() as u64),
            ..SpoolConfig::default()
        }),
    );
    let mut most = 0;
    for seq in 1..=50 {
        up.enqueue(session, frame(seq));
        if seq % 10 == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            most = most.max(up.pending_len_for_tests(session).await);
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    most = most.max(up.pending_len_for_tests(session).await);
    assert!(
        most <= bound,
        "at most {bound} frames in memory; saw {most}"
    );
    // The marker is written when a run of drops begins (and every 256 drops),
    // so it already names the first dropped frame.
    let dropped = upload_dropped(recordings.path(), session).expect("the drops are recorded");
    let first = dropped.ranges[0][0];
    assert!(
        first > bound as u64,
        "the queued frames are kept: {dropped:?}"
    );

    // The hub comes back; the queue drains, so the next frames are taken.
    hub.stopped.store(false, Ordering::SeqCst);
    let h = hub.clone();
    wait_until(
        "the kept frames reaching the hub",
        Duration::from_secs(60),
        || h.received(session).len() as u64 >= first - 1,
    )
    .await;
    for seq in 51..=55 {
        up.enqueue(session, frame(seq));
    }
    let h = hub.clone();
    wait_until(
        "the frames after the gap reaching the hub",
        Duration::from_secs(60),
        || h.received(session).last() == Some(&55),
    )
    .await;
    let expected: Vec<u64> = (1..first).chain(51..=55).collect();
    assert_eq!(
        hub.received(session),
        expected,
        "each kept frame once, in order"
    );
    for batch in hub.batches(session) {
        assert!(
            batch.windows(2).all(|w| w[1] == w[0] + 1),
            "a batch spans the gap: {batch:?}"
        );
    }
    // The run ended when frame 51 was queued: the marker is complete, and the
    // newest frames, through 50, were the ones dropped.
    let last = 50;
    let dropped = upload_dropped(recordings.path(), session).expect("the marker");
    assert_eq!(dropped.dropped_frames, last - first + 1);
    assert_eq!(dropped.ranges, vec![[first, last]]);
    assert_eq!(
        log.lines_with("dropping the newest frames"),
        1,
        "warned when the run began"
    );
    let errors = log.lines_with("frames were dropped");
    assert_eq!(errors, 1, "one error for the run, when it ended");
    assert!(
        std::fs::read_to_string(&log.path)
            .unwrap()
            .contains(&format!("dropped_frames={}", last - first + 1)),
        "the error counts the run"
    );
    up.stop().await;
}

/// A crash during the write of the spool's last entry leaves it torn: the
/// next daemon drops it (its length or checksum fails) and sends the entries
/// before it. The torn frame was never acknowledged, so the producer sends it
/// again, and it arrives once.
#[tokio::test(flavor = "current_thread")]
async fn a_torn_last_spool_entry_is_skipped_and_the_entries_before_it_still_upload() {
    let log = TestLog::new("torn-entry");
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub().await;
    hub.stopped.store(true, Ordering::SeqCst);
    let session = "spool-torn";
    {
        let first = uploader(&url, recordings.path(), Some(SpoolConfig::default()));
        for seq in 1..=8 {
            first.enqueue(session, frame(seq));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        first.stop().await;
    }
    let files = spool_files(recordings.path(), session);
    let last = files.last().expect("a spool segment");
    let len = std::fs::metadata(last).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(last)
        .unwrap()
        .set_len(len - 5)
        .unwrap();

    hub.stopped.store(false, Ordering::SeqCst);
    let second = uploader(&url, recordings.path(), Some(SpoolConfig::default()));
    second.resume_spooled_sessions().await;
    let h = hub.clone();
    wait_until(
        "the entries before the torn one reaching the hub",
        Duration::from_secs(30),
        || h.received(session).len() >= 7,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(hub.received(session), (1..=7).collect::<Vec<u64>>());
    assert_eq!(
        log.lines_with("a torn entry ends this upload spool segment"),
        1
    );
    // The producer sends the frame it never saw acknowledged again.
    second.enqueue(session, frame(8));
    let h = hub.clone();
    wait_until(
        "the resent frame reaching the hub",
        Duration::from_secs(30),
        || h.received(session).len() >= 8,
    )
    .await;
    assert_eq!(hub.received(session), (1..=8).collect::<Vec<u64>>());
    second.stop().await;
}

/// A daemon under a third-party grant keeps no spool: the upload frames carry
/// the session's events in full, which its recording deliberately keeps only
/// as digests, so none of their bytes may reach the disk (its queue stays in
/// memory). The process's grant marker decides it, as it does for
/// `events.ahr` (`ah_config_types::session_trust`); nextest runs each test in
/// its own process, so setting it here touches no other test.
#[tokio::test(flavor = "current_thread")]
async fn a_session_under_a_third_party_grant_puts_none_of_its_frames_on_disk() {
    let _log = TestLog::new("third-party");
    // SAFETY: this test's own process, before any thread reads it.
    unsafe {
        std::env::set_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV, "1");
    }
    let recordings = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(recordings.path().join("spool-granted")).unwrap();
    let (url, hub) = spawn_hub().await;
    hub.stopped.store(true, Ordering::SeqCst);
    let session = "spool-granted";
    let client = RestClient::from_url(&url, AuthConfig::default()).expect("a REST client");
    // The default spool choice, as the daemon makes it.
    let up = AhrUploader::with_client(client, recordings.path().to_path_buf());
    let secret = b"payload-the-grant-keeps-off-disk".to_vec();
    for seq in 1..=10 {
        let mut payload = secret.clone();
        payload.extend_from_slice(format!("-{seq}").as_bytes());
        up.enqueue(session, frame_with(seq, payload));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        spool_files(recordings.path(), session).is_empty(),
        "no spool"
    );
    for entry in walk(recordings.path()) {
        let bytes = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_slice()),
            "{} holds a frame's payload",
            entry.display()
        );
    }
    // The frames are still sent from memory once the hub is back.
    hub.stopped.store(false, Ordering::SeqCst);
    let h = hub.clone();
    wait_until(
        "the frames reaching the hub",
        Duration::from_secs(30),
        || h.received(session).len() >= 10,
    )
    .await;
    assert!(upload_stopped(recordings.path(), session).is_none());
    up.stop().await;
}

/// Every file under `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// A session under a third-party grant has no spool, but its queue keeps
/// the same bound: in an outage longer than the bound, the newest frames are
/// dropped, visibly (a warn when the run begins, one error with its count
/// when it ends, the `.upload-dropped` marker), and no batch spans the gap.
/// No error about an unwritable spool: having none is by design.
#[tokio::test(flavor = "current_thread")]
async fn a_third_party_session_s_queue_stays_bounded_in_an_outage() {
    let log = TestLog::new("third-party-bounded");
    // SAFETY: this test's own process, before any thread reads it.
    unsafe {
        std::env::set_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV, "1");
    }
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub().await;
    hub.stopped.store(true, Ordering::SeqCst);
    let session = "spool-granted-bounded";
    let bound = 8;
    let client = RestClient::from_url(&url, AuthConfig::default()).expect("a REST client");
    // The default spool choice (none, under the grant), with a small bound.
    let up = AhrUploader::with_client(client, recordings.path().to_path_buf())
        .with_queue_bound(bound, usize::MAX);
    let mut most = 0;
    for seq in 1..=50 {
        up.enqueue(session, frame(seq));
        if seq % 10 == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            most = most.max(up.pending_len_for_tests(session).await);
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    most = most.max(up.pending_len_for_tests(session).await);
    assert!(
        most <= bound,
        "at most {bound} frames in memory; saw {most}"
    );
    assert!(
        spool_files(recordings.path(), session).is_empty(),
        "still no spool"
    );
    let dropped = upload_dropped(recordings.path(), session).expect("the drops are recorded");
    assert_eq!(
        dropped.ranges[0][0],
        bound as u64 + 1,
        "the queued frames are kept"
    );

    hub.stopped.store(false, Ordering::SeqCst);
    let h = hub.clone();
    wait_until(
        "the kept frames reaching the hub",
        Duration::from_secs(60),
        || h.received(session).len() >= bound,
    )
    .await;
    for seq in 51..=55 {
        up.enqueue(session, frame(seq));
    }
    let h = hub.clone();
    wait_until(
        "the frames after the gap reaching the hub",
        Duration::from_secs(60),
        || h.received(session).last() == Some(&55),
    )
    .await;
    let expected: Vec<u64> = (1..=bound as u64).chain(51..=55).collect();
    assert_eq!(
        hub.received(session),
        expected,
        "each kept frame once, in order"
    );
    for batch in hub.batches(session) {
        assert!(
            batch.windows(2).all(|w| w[1] == w[0] + 1),
            "a batch spans the gap: {batch:?}"
        );
    }
    let dropped = upload_dropped(recordings.path(), session).expect("the marker");
    assert_eq!(dropped.dropped_frames, 50 - bound as u64);
    assert_eq!(dropped.ranges, vec![[bound as u64 + 1, 50]]);
    assert_eq!(log.lines_with("dropping the newest frames"), 1);
    assert_eq!(log.lines_with("frames were dropped"), 1);
    assert_eq!(
        log.lines_with("upload spool cannot be written"),
        0,
        "no spool, by design"
    );
    up.stop().await;
}
