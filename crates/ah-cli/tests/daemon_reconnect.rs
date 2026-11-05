// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9 integration tests: foreground recorder reconnection on daemon restart.
//!
//! Acceptance coverage map (I1–I3):
//! - I1 — RegisterSession round-trip + resume — covered as a unit test
//!   in `crates/ah-core/src/task_manager_wire.rs::tests`. This file
//!   focuses on the integration-level behaviors.
//! - I2 — recorder retries on UDS write failure within 5 s.
//! - I3 — events.ahr is contiguous, no duplicates, no gaps after a
//!   daemon-restart-mid-session scenario.

#![cfg(unix)]

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use ah_server::client::EnsureDaemonOptions;
use ah_server::recorder::DaemonSessionClient;
use anyhow::Result;
use std::io::Write as _;
use tokio::time::Instant;

const INITIAL_DAEMON_STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const DAEMON_RECONNECT_TIMEOUT: Duration = Duration::from_secs(5);

struct ReconnectFailureLog {
    path: PathBuf,
    file: std::fs::File,
}

impl ReconnectFailureLog {
    fn new(test_name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-daemon-reconnect-{test_name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create daemon reconnect test log");
        Self { path, file }
    }
}

impl Drop for ReconnectFailureLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct TestEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let task_manager_sock = tmp.path().join("tm.sock");
        let recordings_dir = tmp.path().join("recordings");
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
        }
    }

    #[allow(dead_code)]
    fn make_serve_args(&self, idle_timeout: u64) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(idle_timeout),
            daemon_child: false,
            pid_file: Some(self.pid_file.clone()),
            control_sock: Some(self.control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(self.task_manager_sock.clone()),
            no_recording: false,
            recordings_dir: Some(self.recordings_dir.clone()),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        }
    }
}

async fn wait_for_pid_file_with_tm_sock(
    path: &std::path::Path,
    timeout: Duration,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.task_manager_sock.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

async fn wait_until<F: Fn() -> bool>(predicate: F, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    predicate()
}

/// Build the in-process daemon spawn closure used by `DaemonSessionClient::open_for_tests`.
/// Each call increments `counter` and clears any previously-spawned PID file/socket
/// state to mimic a fresh daemon process.
fn make_inproc_daemon(
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
    counter: Arc<AtomicUsize>,
    stop_flag: Arc<AtomicBool>,
) -> impl Fn(
    EnsureDaemonOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
+ Send
+ Sync
+ 'static {
    move |_opts| {
        let pid_file = pid_file.clone();
        let control_sock = control_sock.clone();
        let task_manager_sock = task_manager_sock.clone();
        let recordings_dir = recordings_dir.clone();
        let counter = counter.clone();
        let stop_flag = stop_flag.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            stop_flag.store(false, Ordering::SeqCst);
            tokio::task::spawn_blocking(move || {
                // A process crash destroys every spawned task. Give each
                // simulated daemon its own runtime so dropping ServeArgs also
                // destroys recorder handlers and their delayed disconnect
                // markers before the replacement daemon starts.
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?;
                let stop_flag_clone = stop_flag.clone();
                let serve_args = ServeArgs {
                    idle_timeout: Some(60),
                    daemon_child: false,
                    pid_file: Some(pid_file.clone()),
                    control_sock: Some(control_sock.clone()),
                    rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    rest_port: None,
                    no_rest: true,
                    webui_pid_file: None,
                    acp_sock: None,
                    no_acp: true,
                    task_manager_sock: Some(task_manager_sock.clone()),
                    no_recording: false,
                    recordings_dir: Some(recordings_dir.clone()),
                    remote_server: None,
                    target_tokens_per_sec: None,
                    upgrade_from: None,
                };
                let result = runtime.block_on(async move {
                    tokio::select! {
                        res = serve_args.run() => res,
                        _ = async {
                            while !stop_flag_clone.load(Ordering::SeqCst) {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        } => Ok(()),
                    }
                });
                drop(runtime);
                let _ = std::fs::remove_file(&pid_file);
                let _ = std::fs::remove_file(&control_sock);
                let _ = std::fs::remove_file(&task_manager_sock);
                result
            })
            .await
            .map_err(|err| anyhow::anyhow!("simulated daemon thread failed: {err}"))?
        })
    }
}

/// I2: send 5 events successfully. Kill the daemon. Send a 6th event —
/// assert the client doesn't error (it queues). Re-spawn the daemon, send
/// a 7th. All 7 events must end up in events.ahr within 5 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn recorder_retries_on_uds_write_failure() {
    let mut log = ReconnectFailureLog::new("recorder-retries-on-uds-write-failure");
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        counter.clone(),
        stop_flag.clone(),
    );

    let session_id = "i2-session";
    let mut client = DaemonSessionClient::open_for_tests(
        session_id.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );
    client.set_overall_timeout_for_tests(INITIAL_DAEMON_STARTUP_TIMEOUT);

    // Send 5 events.
    for ts in 1..=5u64 {
        client.send(SessionEvent::status(SessionStatus::Running, ts)).await.unwrap();
    }

    // Wait for the daemon to publish its PID file + tm sock so we know
    // the writes have actually been flushed.
    let _pid = wait_for_pid_file_with_tm_sock(&env.pid_file, INITIAL_DAEMON_STARTUP_TIMEOUT)
        .await
        .expect("daemon should have published PID file");

    // Give the daemon a moment to drain (the writes are async on the
    // client side and the daemon's reader loop must run).
    tokio::time::sleep(Duration::from_millis(200)).await;

    let path = events_ahr_path(&env.recordings_dir, session_id);
    let events_after_5 = reconstruct_session_events(&path).unwrap();
    writeln!(log.file, "phase_1_events={events_after_5:#?}").expect("write phase 1 test log");
    assert_eq!(
        events_after_5.len(),
        5,
        "expected 5 events after first batch"
    );
    client.set_overall_timeout_for_tests(DAEMON_RECONNECT_TIMEOUT);

    // Kill the daemon by flipping the stop flag and force-disconnecting
    // the client's stream. Wait for the PID file to disappear so we know
    // the daemon really exited.
    stop_flag.store(true, Ordering::SeqCst);
    client.force_disconnect_for_tests();
    let pid_file = env.pid_file.clone();
    let pid_gone = wait_until(move || !pid_file.exists(), Duration::from_secs(3)).await;
    writeln!(log.file, "pid_removed_after_stop={pid_gone}").expect("write stop test log");
    assert!(pid_gone, "daemon PID file should disappear after stop");

    // Send the 6th event — must NOT error. The client queues it and
    // the next reconnect attempt will replay.
    let send_started = Instant::now();
    client.send(SessionEvent::status(SessionStatus::Running, 6)).await.unwrap();

    // Re-spawn: just send the 7th event; the client's reconnect logic
    // will trigger ensure_daemon_running again and the in-process spawn
    // closure will fire a second time.
    client.send(SessionEvent::status(SessionStatus::Running, 7)).await.unwrap();

    // Wait for events 6 and 7 to land. Bounded at 5s per spec.
    let path_clone = path.clone();
    let saw_seven = wait_until(
        move || reconstruct_session_events(&path_clone).map(|v| v.len() >= 7).unwrap_or(false),
        Duration::from_secs(5),
    )
    .await;
    assert!(
        saw_seven,
        "events 6 and 7 must reach events.ahr within 5s of reconnect"
    );

    let elapsed = send_started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "reconnect + replay should complete within 10s, took {:?}",
        elapsed
    );

    // Verify the spawn closure ran at least twice (cold + reconnect).
    assert!(
        counter.load(Ordering::SeqCst) >= 2,
        "spawn closure should have fired at least twice (initial + reconnect), got {}",
        counter.load(Ordering::SeqCst)
    );

    let final_events = reconstruct_session_events(&path).unwrap();
    writeln!(
        log.file,
        "reconnect_elapsed={elapsed:?} spawn_count={} final_events={final_events:#?}",
        counter.load(Ordering::SeqCst)
    )
    .expect("write final reconnect test log");
    assert_eq!(
        final_events.len(),
        7,
        "expected 7 events total, got {}",
        final_events.len()
    );

    let _ = client.close().await;
    stop_flag.store(true, Ordering::SeqCst);
}

/// I3: drive 10 events, kill the daemon at event 5, confirm reconnect,
/// drive 5 more (total 10). The resulting events.ahr must contain
/// exactly 10 events, in order, no duplicates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn events_ahr_contiguous_after_daemon_restart() {
    let mut log = ReconnectFailureLog::new("events-ahr-contiguous-after-daemon-restart");
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        counter.clone(),
        stop_flag.clone(),
    );

    let session_id = "i3-session";
    let mut client = DaemonSessionClient::open_for_tests(
        session_id.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );
    client.set_overall_timeout_for_tests(INITIAL_DAEMON_STARTUP_TIMEOUT);

    // Phase 1: send 5 events with monotonically increasing timestamps.
    for ts in 1..=5u64 {
        client.send(SessionEvent::status(SessionStatus::Running, ts)).await.unwrap();
    }

    let _pid = wait_for_pid_file_with_tm_sock(&env.pid_file, INITIAL_DAEMON_STARTUP_TIMEOUT)
        .await
        .expect("daemon should publish pid file");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let path = events_ahr_path(&env.recordings_dir, session_id);
    let after_5 = reconstruct_session_events(&path).unwrap();
    writeln!(log.file, "phase_1_events={after_5:#?}").expect("write phase 1 test log");
    assert_eq!(after_5.len(), 5, "phase 1: expected 5 events on disk");
    client.set_overall_timeout_for_tests(DAEMON_RECONNECT_TIMEOUT);

    // Kill the daemon mid-session.
    stop_flag.store(true, Ordering::SeqCst);
    client.force_disconnect_for_tests();
    let pid_file = env.pid_file.clone();
    let pid_gone = wait_until(move || !pid_file.exists(), Duration::from_secs(3)).await;
    writeln!(log.file, "pid_removed_after_stop={pid_gone}").expect("write stop test log");
    assert!(pid_gone, "daemon PID file must disappear after kill");

    // Phase 2: send 5 more events with timestamps 6..=10. The producer
    // does NOT replay 1..=5 because they're already confirmed_seq <= 5;
    // however, the protocol's de-dup must still drop any potential
    // duplicates if the producer's pending queue did contain them.
    for ts in 6..=10u64 {
        client.send(SessionEvent::status(SessionStatus::Running, ts)).await.unwrap();
    }

    // Wait for all 10 events to be visible on disk. Bounded at 30s
    // per spec hard constraint (we use 10s here since reconnect should
    // complete in 5s).
    let path_clone = path.clone();
    let saw_ten = wait_until(
        move || reconstruct_session_events(&path_clone).map(|v| v.len() >= 10).unwrap_or(false),
        Duration::from_secs(10),
    )
    .await;
    assert!(
        saw_ten,
        "all 10 events must land in events.ahr after reconnect"
    );

    let final_events = reconstruct_session_events(&path).unwrap();
    assert_eq!(
        final_events.len(),
        10,
        "expected exactly 10 events (no duplicates, no gaps), got {}",
        final_events.len()
    );

    // Verify timestamps are 1..=10 monotonic — ensures ordering and
    // no duplicates.
    let mut last_ts: u64 = 0;
    let mut seen_timestamps: Vec<u64> = Vec::new();
    for ev in &final_events {
        match ev {
            SessionEvent::Status(s) => {
                assert_eq!(s.status, SessionStatus::Running);
                assert!(
                    s.timestamp > last_ts,
                    "events must be strictly increasing: {} <= {}",
                    s.timestamp,
                    last_ts
                );
                last_ts = s.timestamp;
                seen_timestamps.push(s.timestamp);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }
    assert_eq!(
        seen_timestamps,
        (1..=10u64).collect::<Vec<_>>(),
        "timestamps should form contiguous 1..=10"
    );
    writeln!(
        log.file,
        "spawn_count={} timestamps={seen_timestamps:?} final_events={final_events:#?}",
        counter.load(Ordering::SeqCst)
    )
    .expect("write final continuity test log");

    // Spawn closure should have fired at least twice.
    assert!(
        counter.load(Ordering::SeqCst) >= 2,
        "spawn closure should fire >= 2 times across the restart, got {}",
        counter.load(Ordering::SeqCst)
    );

    let _ = client.close().await;
    stop_flag.store(true, Ordering::SeqCst);
}

/// A recorder opened inside the backoff window of a daemon discovery its
/// launcher already failed (`DaemonSessionClient::defer_discovery_after_failure`,
/// how a foreground launch hands its failed daemon start to its recorder)
/// keeps every event it is given meanwhile, starts no daemon until the window
/// — sized to the failed start's cost, not to the client's own 100 ms first
/// step — has passed, and then delivers all of them, in order and once each,
/// to the daemon that comes up.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn deferred_recorder_delivers_queued_events_to_a_daemon_that_comes_up_later() {
    /// What the launcher's failed daemon start cost, as it reports it.
    const FAILED_START: Duration = Duration::from_millis(1500);
    /// Past the client's own first backoff steps (100 and 200 ms), inside
    /// [`FAILED_START`].
    const INSIDE_THE_WINDOW: Duration = Duration::from_millis(400);
    /// How long the in-process daemon may take to come up, and its events to
    /// land, once the window has passed. Generous because a cold daemon start
    /// in a loaded full-suite run took over 10 s; nothing here is timed
    /// against it.
    const LOADED_HOST_BUDGET: Duration = Duration::from_secs(60);

    let mut log = ReconnectFailureLog::new("deferred-recorder-delivers-queued-events");
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        counter.clone(),
        stop_flag.clone(),
    );
    let session_id = "deferred-session";
    let mut client = DaemonSessionClient::open_for_tests(
        session_id.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );
    client.set_overall_timeout_for_tests(INITIAL_DAEMON_STARTUP_TIMEOUT);
    client.defer_discovery_after_failure(FAILED_START);
    let deferred_at = Instant::now();

    // Inside the window: the events are kept, and no daemon is started.
    assert!(
        client.send(SessionEvent::status(SessionStatus::Running, 1)).await.is_err(),
        "inside the window the daemon is not dialed"
    );
    tokio::time::sleep(INSIDE_THE_WINDOW).await;
    assert!(
        client.send(SessionEvent::status(SessionStatus::Running, 2)).await.is_err(),
        "still inside the window {INSIDE_THE_WINDOW:?} later"
    );
    writeln!(
        log.file,
        "spawns_inside_window={}",
        counter.load(Ordering::SeqCst)
    )
    .expect("write window test log");
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "no discovery runs inside a window sized to the failed start ({FAILED_START:?})"
    );

    // Once the window has passed, the next send starts the daemon and the
    // queued events go first.
    tokio::time::sleep_until(deferred_at + FAILED_START + Duration::from_millis(100)).await;
    client.set_overall_timeout_for_tests(LOADED_HOST_BUDGET);
    client
        .send(SessionEvent::status(SessionStatus::Running, 3))
        .await
        .expect("after the window the daemon is started and reached");
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "one discovery, after the window"
    );

    let path = events_ahr_path(&env.recordings_dir, session_id);
    let path_clone = path.clone();
    let saw_three = wait_until(
        move || reconstruct_session_events(&path_clone).map(|v| v.len() >= 3).unwrap_or(false),
        LOADED_HOST_BUDGET,
    )
    .await;
    let events = reconstruct_session_events(&path).unwrap_or_default();
    writeln!(log.file, "events={events:#?}").expect("write events test log");
    assert!(
        saw_three,
        "the two queued events and the third reach the daemon: {events:?}"
    );
    let timestamps: Vec<u64> = events
        .iter()
        .map(|event| match event {
            SessionEvent::Status(status) => status.timestamp,
            other => panic!("unexpected event variant: {other:?}"),
        })
        .collect();
    assert_eq!(
        timestamps,
        vec![1, 2, 3],
        "every event queued while the daemon was unreachable arrives, in order, once"
    );

    let _ = client.close().await;
    stop_flag.store(true, Ordering::SeqCst);
}
