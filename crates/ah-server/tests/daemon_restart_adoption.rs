// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon restart while interactive sessions run: the new daemon adopts a
//! session when its recorder reconnects (`specs/Auto-Daemonization.md`
//! § Foreground reconnection (daemon restart)), and marks `interrupted` (a
//! lost execution, `specs/Session-Activity-States.md` NI-OD5) the sessions no
//! recorder returns for.
//!
//! Each scenario runs the production startup reconciliation — the pass over
//! the persisted rows the daemon runs before publishing its REST endpoint
//! (`crates/ah-cli/src/daemon/runtime.rs`), then the recording aggregator's
//! grace-aware pass — over a database and a recordings directory a previous
//! daemon left, and reconnects the session's recorder the way the recorder
//! does: its control link within the link's reconnect backoff, its event
//! producer only with its next event.
//!
//! Issue 2026-10-31-a-daemon-restart-marks-a-running-interactive-session-stopped.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::task_manager_wire::{
    RegisterRecorderControlPayload, RegisterSessionPayload, SessionEventSeqPayload,
    TaskManagerMessage,
};
use ah_ipc::IpcListener;
use ah_local_db::{Database, SessionRecord, SessionStore, TenantContext};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use ah_rest_server::reconnect_window::ReconnectWindow;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_server::recorder::RecordingAggregator;

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-daemon-restart-adoption-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn write(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A database and a recordings directory, as a daemon leaves them.
struct Host {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    recordings: PathBuf,
    db: std::sync::Arc<Database>,
}

impl Host {
    async fn new() -> Self {
        Self::with_database(None).await
    }

    /// A host whose daemon database is `db` (a REST server's, for a scenario
    /// that reads the sessions over REST), or a new one.
    async fn with_database(db: Option<std::sync::Arc<Database>>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let db = match db {
            Some(db) => db,
            None => {
                let db_url = format!("sqlite:{}", root.join("daemon.sqlite").display());
                std::sync::Arc::new(Database::open(&db_url, &Default::default()).await.unwrap())
            }
        };
        Self {
            _tmp: tmp,
            root,
            recordings,
            db,
        }
    }

    fn sessions(&self) -> SessionStore {
        SessionStore::new(self.db.pool(), &TenantContext::default())
    }

    /// What the previous daemon left of a session: its row `running`, and its
    /// recording `running` followed by `tail`.
    async fn previous_daemon_left(&self, session_id: &str, tail: &[SessionEvent]) {
        let record = SessionRecord::new(session_id, "running", "2026-11-03T06:00:00Z");
        self.sessions().insert(&record).await.unwrap();
        let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
            self.recordings.clone(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let started = now_ms() - 60_000;
        let mut events = vec![
            SessionEvent::status(SessionStatus::Running, started),
            SessionEvent::log(SessionLogLevel::Info, "working".into(), None, started + 1),
        ];
        events.extend_from_slice(tail);
        for (idx, event) in events.iter().enumerate() {
            registry.write_event(session_id, event, idx as u32).unwrap();
        }
        registry.finalize_session(session_id);
    }

    /// The new daemon's start, as production runs it: the pass over the
    /// persisted rows before the REST endpoint is published, then an
    /// aggregator over the same recordings and database whose grace-aware
    /// reconciliation starts with it. Returns the aggregator's socket.
    async fn restart_daemon(&self, startup_grace: Duration) -> Daemon {
        self.restart_daemon_with(
            Some(startup_grace),
            ReconnectWindow::default(),
            HashMap::new(),
        )
        .await
    }

    /// The same, with the REST server's reconnect window handed to the
    /// aggregator as the daemon hands it (`crates/ah-cli/src/daemon/runtime.rs`).
    /// Without a grace the start reconciles nothing, as a hot hand-over's
    /// successor does (`startup_stale_session_reconciliation`).
    async fn restart_daemon_with_window(
        &self,
        startup_grace: Option<Duration>,
        window: ReconnectWindow,
    ) -> Daemon {
        self.restart_daemon_with(startup_grace, window, HashMap::new()).await
    }

    /// [`Self::restart_daemon`] while the activation store names a live
    /// runner for each session of `runners`, the process given
    /// (`crates/ah-cli/src/daemon/live_runners.rs`).
    async fn restart_daemon_with_live_runners(
        &self,
        startup_grace: Duration,
        runners: HashMap<String, u32>,
    ) -> Daemon {
        self.restart_daemon_with(Some(startup_grace), ReconnectWindow::default(), runners)
            .await
    }

    async fn restart_daemon_with(
        &self,
        startup_grace: Option<Duration>,
        window: ReconnectWindow,
        runners: HashMap<String, u32>,
    ) -> Daemon {
        let Some(startup_grace) = startup_grace else {
            let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
                self.recordings.clone(),
                Some(self.db.pool().clone()),
                Duration::from_millis(200),
                Duration::ZERO,
            )
            .with_reconnect_window(window);
            return self.serve(aggregator);
        };
        let live_runner_sessions: HashSet<String> = runners
            .iter()
            .filter(|(_, pid)| ah_server::pidfile::is_pid_alive(**pid))
            .map(|(session_id, _)| session_id.clone())
            .collect();
        let probe: ah_server::recorder::LiveRunnerProbe = Arc::new(move |session_id: &str| {
            runners
                .get(session_id)
                .is_some_and(|pid| ah_server::pidfile::is_pid_alive(*pid))
        });
        let tenant = TenantContext::default();
        let ended_at = chrono::Utc::now().to_rfc3339();
        ah_rest_server::startup_reconciliation::settle_running_sessions_whose_events_ended(
            self.db.pool(),
            &tenant,
        )
        .await
        .unwrap();
        ah_server::session_adoption::interrupt_persisted_running_sessions(
            self.db.pool(),
            &tenant,
            Some(&self.recordings),
            &live_runner_sessions,
            &ended_at,
        )
        .await
        .unwrap();
        let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            self.recordings.clone(),
            Some(self.db.pool().clone()),
            Duration::from_millis(200),
            startup_grace,
        )
        .with_reconnect_window(window)
        .with_live_runner_probe(Some(probe));
        aggregator.spawn_startup_stale_recording_reconciliation();
        self.serve(aggregator)
    }

    /// Accept recorder connections for `aggregator` on a new socket.
    fn serve(&self, aggregator: RecordingAggregator) -> Daemon {
        let socket = self.root.join(format!("tm-{}.sock", now_ms()));
        let mut listener = IpcListener::bind(&socket).unwrap();
        let accept = tokio::spawn(async move {
            while let Ok((stream, peer)) = listener.accept_with_peer().await {
                let aggregator = aggregator.clone();
                tokio::spawn(async move {
                    let _ = aggregator.handle_connection_from(stream, peer).await;
                });
            }
        });
        Daemon { socket, accept }
    }

    fn statuses(&self, session_id: &str) -> Vec<SessionStatus> {
        reconstruct_session_events(&events_ahr_path(&self.recordings, session_id))
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status),
                _ => None,
            })
            .collect()
    }

    async fn row(&self, session_id: &str) -> (String, Option<String>) {
        let row = self.sessions().get(session_id).await.unwrap().unwrap();
        (row.status, row.ended_at)
    }
}

struct Daemon {
    socket: PathBuf,
    accept: tokio::task::JoinHandle<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// A process the test owns, killed and reaped when dropped.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

/// The recorder's control link reconnecting, as `recorder_control_link` does:
/// its registration, then its `BacklogFloor`.
async fn control_link_reconnects(socket: &Path, session_id: &str) -> ah_ipc::BoxedIpcStream {
    let capability = ah_core::recorder_control::RecorderControlCapability::mint();
    let mut stream = ah_ipc::connect(socket).await.unwrap();
    TaskManagerMessage::RegisterRecorderControl(RegisterRecorderControlPayload::new(
        session_id,
        None,
        &capability,
    ))
    .write_to(&mut stream)
    .await
    .unwrap();
    let verdict = tokio::time::timeout(
        Duration::from_secs(5),
        TaskManagerMessage::read_from(&mut stream),
    )
    .await
    .expect("a verdict in time")
    .expect("a verdict");
    assert_eq!(
        verdict,
        TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
        )
    );
    TaskManagerMessage::BacklogFloor(0).write_to(&mut stream).await.unwrap();
    stream
}

/// The recorder's event producer reconnecting with its next event.
async fn event_producer_reconnects(socket: &Path, session_id: &str) -> ah_ipc::BoxedIpcStream {
    let mut stream = ah_ipc::connect(socket).await.unwrap();
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 2,
    })
    .write_to(&mut stream)
    .await
    .unwrap();
    let event = SessionEvent::log(
        SessionLogLevel::Info,
        "the operator typed".into(),
        None,
        now_ms(),
    );
    TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(3, &event))
        .write_to(&mut stream)
        .await
        .unwrap();
    stream
}

async fn wait_until<F, Fut>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if condition().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The fleet's case: an idle session whose recorder is not back before the
/// start's grace has passed is stopped, and when its recorder does reconnect
/// — the event producer with the operator's next keystroke, or a control link
/// that was slow to return — the session reads `running` again, in its row
/// (no `ended_at`) and as the latest status of its recording.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_stopped_at_startup_runs_again_once_its_recorder_reconnects() {
    let mut log = TestLog::new("revived");
    let host = Host::new().await;
    let (by_producer, by_control) = ("sess-idle-producer", "sess-slow-control-link");
    for session_id in [by_producer, by_control] {
        host.previous_daemon_left(session_id, &[]).await;
    }
    let daemon = host.restart_daemon(Duration::from_millis(300)).await;
    for session_id in [by_producer, by_control] {
        assert_eq!(
            host.row(session_id).await.0,
            "running",
            "the start's pass over the rows leaves a session whose recorder may return to the aggregator"
        );
    }

    // No recorder within the grace: both are interrupted (a lost execution
    // nobody decided, NI-OD5), row and recording.
    for session_id in [by_producer, by_control] {
        assert!(
            wait_until(Duration::from_secs(10), || async {
                host.row(session_id).await.0 == "interrupted"
            })
            .await,
            "{session_id} is interrupted once the grace passed"
        );
        assert_eq!(
            host.statuses(session_id).last(),
            Some(&SessionStatus::Interrupted)
        );
    }

    let _producer = event_producer_reconnects(&daemon.socket, by_producer).await;
    let _control = control_link_reconnects(&daemon.socket, by_control).await;
    for session_id in [by_producer, by_control] {
        let revived = wait_until(Duration::from_secs(10), || async {
            host.row(session_id).await == ("running".to_string(), None)
        })
        .await;
        let statuses = host.statuses(session_id);
        let row = host.row(session_id).await;
        log.write(format!("{session_id}: statuses={statuses:?} row={row:?}"));
        assert!(
            revived,
            "{session_id}'s row is running with no end again: {row:?}"
        );
        assert_eq!(
            statuses,
            vec![
                SessionStatus::Running,
                SessionStatus::Interrupted,
                SessionStatus::Running
            ],
            "{session_id}'s recording keeps the interruption and reads running again"
        );
    }
}

/// A live recorder's control link is back within its reconnect backoff,
/// inside the start's grace: the session is never stopped at all, not even
/// in its row before the REST endpoint is published.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_control_link_back_within_the_grace_keeps_the_session_running() {
    let mut log = TestLog::new("spared");
    let host = Host::new().await;
    let session_id = "sess-live-control-link";
    host.previous_daemon_left(session_id, &[]).await;
    let daemon = host.restart_daemon(Duration::from_millis(600)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let _control = control_link_reconnects(&daemon.socket, session_id).await;
    tokio::time::sleep(Duration::from_millis(1_000)).await;

    let statuses = host.statuses(session_id);
    let row = host.row(session_id).await;
    log.write(format!("statuses={statuses:?} row={row:?}"));
    assert_eq!(statuses, vec![SessionStatus::Running]);
    assert_eq!(row, ("running".to_string(), None));
}

/// What ended stays ended: a session whose recording ended by its own
/// terminal status, by the disconnect marker after its live recorder left,
/// or by its agent's exit is not made running by a recorder connecting for
/// it after the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_ended_is_not_revived_by_a_reconnecting_recorder() {
    let mut log = TestLog::new("not-revived");
    let host = Host::new().await;
    let t = now_ms() - 30_000;
    let ended = [
        (
            "sess-completed",
            vec![SessionEvent::status(SessionStatus::Completed, t)],
            vec![SessionStatus::Running, SessionStatus::Completed],
        ),
        // A disconnect marker as a daemon before NI-OD5 wrote it, and as
        // one writes it now.
        (
            "sess-disconnect-marker",
            vec![SessionEvent::status(SessionStatus::Stopped, t)],
            vec![SessionStatus::Running, SessionStatus::Stopped],
        ),
        (
            "sess-disconnect-marker-interrupted",
            vec![SessionEvent::status(SessionStatus::Interrupted, t)],
            vec![SessionStatus::Running, SessionStatus::Interrupted],
        ),
        (
            "sess-agent-exited",
            vec![SessionEvent::log(
                SessionLogLevel::Info,
                "[exit] status=0".into(),
                None,
                t,
            )],
            vec![SessionStatus::Running, SessionStatus::Interrupted],
        ),
    ];
    for (session_id, tail, _) in &ended {
        host.previous_daemon_left(session_id, tail).await;
    }
    let daemon = host.restart_daemon(Duration::from_millis(200)).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let mut links = Vec::new();
    for (session_id, _, _) in &ended {
        links.push(event_producer_reconnects(&daemon.socket, session_id).await);
        links.push(control_link_reconnects(&daemon.socket, session_id).await);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    for (session_id, _, expected) in &ended {
        let statuses = host.statuses(session_id);
        let row = host.row(session_id).await;
        log.write(format!("{session_id}: statuses={statuses:?} row={row:?}"));
        assert_eq!(&statuses, expected, "{session_id} stays as it ended");
        assert_ne!(row.0, "running", "{session_id}'s row is not revived");
        assert!(row.1.is_some(), "{session_id}'s row keeps its end");
    }
}

fn logs(host: &Host, session_id: &str) -> Vec<String> {
    reconstruct_session_events(&events_ahr_path(&host.recordings, session_id))
        .unwrap()
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::Log(log) => Some(String::from_utf8_lossy(&log.message).into_owned()),
            _ => None,
        })
        .collect()
}

/// No agent state is lost across a restart (`specs/Auto-Daemonization.md`
/// § Foreground reconnection): the event a recorder's producer reconnects
/// with is recorded, although the recording also holds records the daemon
/// wrote itself (here a command's output, and for the stopped session the
/// start's stop and the revival), which the producer never numbered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_event_a_producer_reconnects_with_is_recorded() {
    let mut log = TestLog::new("no-event-lost");
    let host = Host::new().await;
    let (spared, stopped) = ("sess-spared-producer", "sess-stopped-producer");
    let daemon_output = SessionEvent::log(
        SessionLogLevel::Info,
        "command output".into(),
        None,
        now_ms(),
    );
    host.previous_daemon_left(spared, std::slice::from_ref(&daemon_output)).await;
    host.previous_daemon_left(stopped, std::slice::from_ref(&daemon_output)).await;
    let daemon = host.restart_daemon(Duration::from_millis(300)).await;
    // `spared` keeps its recorder across the grace (its control link), and
    // `stopped` has none until its producer's next event.
    let _control = control_link_reconnects(&daemon.socket, spared).await;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            host.statuses(stopped).last() == Some(&SessionStatus::Interrupted)
        })
        .await,
        "the session with no recorder is interrupted once the grace passed"
    );
    let mut producers = Vec::new();
    for session_id in [spared, stopped] {
        producers.push(event_producer_reconnects(&daemon.socket, session_id).await);
    }
    for session_id in [spared, stopped] {
        let recorded = wait_until(Duration::from_secs(5), || async {
            logs(&host, session_id).iter().any(|message| message == "the operator typed")
        })
        .await;
        let logs = logs(&host, session_id);
        log.write(format!("{session_id}: logs={logs:?}"));
        assert!(
            recorded,
            "{session_id}: the producer's resent event is recorded: {logs:?}"
        );
    }
}

/// A direct session — one another machine registered here and uploads — has
/// no recorder on this machine to return: its origin decides how it stands,
/// and the aggregator never writes into its recording. So the start's pass
/// over the rows stops it as it did before adoption existed (its origin
/// registers it `running` again when it reconnects), rather than leaving it
/// to an aggregator that will not decide it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_session_row_is_stopped_by_the_start_as_before() {
    let mut log = TestLog::new("direct-session");
    let host = Host::new().await;
    let session_id = "sess-direct-from-another-machine";
    host.previous_daemon_left(session_id, &[]).await;
    let mut conn = host.db.pool().acquire().await.unwrap();
    assert!(
        ah_local_db::DirectSessions::insert(
            &mut conn,
            TenantContext::default().org_id().as_str(),
            session_id,
            "device-origin",
            Some("claude"),
            None,
        )
        .await
        .unwrap()
    );
    drop(conn);
    let _daemon = host.restart_daemon(Duration::from_millis(200)).await;
    let row = host.row(session_id).await;
    log.write(format!("row right after the start's pass: {row:?}"));
    assert_eq!(
        row.0, "interrupted",
        "the row pass interrupts a direct session's row"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    let statuses = host.statuses(session_id);
    log.write(format!("statuses={statuses:?}"));
    assert_eq!(
        statuses,
        vec![SessionStatus::Running],
        "nothing is written into a direct session's recording"
    );
}

/// A daemon restart while a session's recorder runs but has not reconnected
/// yet (an idle event producer reconnects only with its next event): the
/// session is not stopped after the grace while that recorder process lives,
/// and is stopped once it exits without reconnecting
/// (`specs/Live-Upgrades.md` § Daemon replacement (LU-M2): "Only a session
/// whose runner has not re-registered within the grace window and whose
/// runner PID is gone becomes `stopped`").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_restart_keeps_live_sessions_running() {
    let mut log = TestLog::new("recorder-alive");
    let host = Host::new().await;
    let session_id = "sess-recorder-alive";
    host.previous_daemon_left(session_id, &[]).await;
    // The recorder the previous daemon saw register: a process that runs on.
    let mut recorder = KillOnDrop(std::process::Command::new("sleep").arg("120").spawn().unwrap());
    ah_server::session_adoption::record_recorder_process(
        &host.recordings,
        session_id,
        recorder.0.id(),
    )
    .unwrap();

    let _daemon = host.restart_daemon(Duration::from_millis(300)).await;
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let statuses = host.statuses(session_id);
    let row = host.row(session_id).await;
    log.write(format!(
        "while the recorder lives: statuses={statuses:?} row={row:?}"
    ));
    assert_eq!(
        statuses,
        vec![SessionStatus::Running],
        "a live recorder's session is not stopped"
    );
    assert_eq!(row, ("running".to_string(), None));

    // The recorder exits without reconnecting: now the session is stopped.
    recorder.0.kill().unwrap();
    recorder.0.wait().unwrap();
    let interrupted = wait_until(Duration::from_secs(15), || async {
        host.row(session_id).await.0 == "interrupted"
    })
    .await;
    let statuses = host.statuses(session_id);
    log.write(format!("after the recorder exited: statuses={statuses:?}"));
    assert!(
        interrupted,
        "a session whose recorder is gone is interrupted"
    );
    assert_eq!(statuses.last(), Some(&SessionStatus::Interrupted));
}

/// What `GET /api/v1/sessions/{id}` and the session list say of `session_id`:
/// its status and whether it is `reconnecting`, from each.
async fn rest_view(
    http: &reqwest::Client,
    harness: &RestHarness,
    session_id: &str,
) -> ((String, bool), (String, bool)) {
    let of = |session: &serde_json::Value| {
        (
            session["status"].as_str().unwrap_or_default().to_string(),
            session["reconnecting"].as_bool().unwrap_or(false),
        )
    };
    let detail: serde_json::Value = http
        .get(format!("{}/api/v1/sessions/{session_id}", harness.rest_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list: serde_json::Value = http
        .get(format!("{}/api/v1/sessions", harness.rest_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed = list["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == session_id))
        .map(of)
        .unwrap_or_default();
    (of(&detail), listed)
}

/// `specs/Live-Upgrades.md` § Display, OD-5 ("a new `reconnecting` state,
/// shown as such, never `stopped`"): after a daemon restart, a session whose
/// recorder lives but has not reconnected reads `running` and `reconnecting`
/// over REST, on its own and in the list, until its control link is back.
/// A session whose recorder is gone is stopped and is not `reconnecting`.
///
/// The REST server is a real one ([`RestHarness`]) over the same database as
/// the aggregator, holding the reconnect window the aggregator is handed, as
/// in the daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_awaiting_its_live_recorder_reads_reconnecting() {
    let mut log = TestLog::new("reconnecting");
    let harness = RestHarness::start(std::sync::Arc::new(TestTaskController::default())).await;
    let host = Host::with_database(Some(harness.db.clone())).await;
    let live = "sess-reconnecting-live";
    let gone = "sess-reconnecting-gone";
    host.previous_daemon_left(live, &[]).await;
    host.previous_daemon_left(gone, &[]).await;
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let recorder = KillOnDrop(std::process::Command::new("sleep").arg("120").spawn().unwrap());
    ah_server::session_adoption::record_recorder_process(&host.recordings, live, recorder.0.id())
        .unwrap();

    let daemon = host
        .restart_daemon_with_window(
            Some(Duration::from_millis(300)),
            harness.reconnect_window.clone(),
        )
        .await;
    let http = reqwest::Client::new();
    let gone_stopped = wait_until(Duration::from_secs(15), || async {
        host.row(gone).await.0 == "interrupted"
    })
    .await;
    let live_view = rest_view(&http, &harness, live).await;
    let gone_view = rest_view(&http, &harness, gone).await;
    log.write(format!(
        "past the grace: live={live_view:?} gone={gone_view:?} gone_stopped={gone_stopped}"
    ));
    assert!(
        gone_stopped,
        "a session whose recorder is gone is interrupted"
    );
    let reconnecting = ("running".to_string(), true);
    assert_eq!(
        live_view,
        (reconnecting.clone(), reconnecting),
        "a live recorder's session reads running and reconnecting, on its own and in the list"
    );
    let interrupted = ("interrupted".to_string(), false);
    assert_eq!(
        gone_view,
        (interrupted.clone(), interrupted),
        "an interrupted session is not reconnecting"
    );

    // Its control link is back: it reads plain `running`.
    let _control = control_link_reconnects(&daemon.socket, live).await;
    let running = ("running".to_string(), false);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let view = loop {
        let view = rest_view(&http, &harness, live).await;
        if view == (running.clone(), running.clone()) || tokio::time::Instant::now() >= deadline {
            break view;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.write(format!("after the control link reconnected: live={view:?}"));
    assert_eq!(
        view,
        (running.clone(), running),
        "a session whose recorder reconnected reads plain running"
    );
}

/// The same after a hot hand-over, whose successor reconciles nothing at its
/// start: only a session whose recorder process still runs reads
/// `reconnecting`. One whose recorder had already exited does not (it will
/// never reconnect), and a recorder that exits while awaited takes its
/// session out of `reconnecting` though nothing stops the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_startup_reconciliation_only_a_live_recorder_reads_reconnecting() {
    let mut log = TestLog::new("reconnecting-handover");
    let harness = RestHarness::start(std::sync::Arc::new(TestTaskController::default())).await;
    let host = Host::with_database(Some(harness.db.clone())).await;
    let live = "sess-handover-live";
    let exited = "sess-handover-exited";
    host.previous_daemon_left(live, &[]).await;
    host.previous_daemon_left(exited, &[]).await;
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut recorder = KillOnDrop(std::process::Command::new("sleep").arg("120").spawn().unwrap());
    ah_server::session_adoption::record_recorder_process(&host.recordings, live, recorder.0.id())
        .unwrap();
    // A recorder that registered with the previous daemon and has exited.
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let gone_pid = gone.id();
    gone.wait().unwrap();
    ah_server::session_adoption::record_recorder_process(&host.recordings, exited, gone_pid)
        .unwrap();

    let _daemon = host.restart_daemon_with_window(None, harness.reconnect_window.clone()).await;
    let http = reqwest::Client::new();
    let live_view = rest_view(&http, &harness, live).await;
    let exited_view = rest_view(&http, &harness, exited).await;
    log.write(format!(
        "after the hand-over: live={live_view:?} exited={exited_view:?}"
    ));
    let reconnecting = ("running".to_string(), true);
    let running = ("running".to_string(), false);
    assert_eq!(live_view, (reconnecting.clone(), reconnecting));
    assert_eq!(
        exited_view,
        (running.clone(), running.clone()),
        "a session whose recorder has exited is not shown as reconnecting"
    );

    // The live recorder exits without reconnecting.
    recorder.0.kill().unwrap();
    recorder.0.wait().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let view = loop {
        let view = rest_view(&http, &harness, live).await;
        if view == (running.clone(), running.clone()) || tokio::time::Instant::now() >= deadline {
            break view;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    log.write(format!("after the recorder exited: live={view:?}"));
    assert_eq!(
        view,
        (running.clone(), running),
        "a session whose recorder exited while awaited is no longer reconnecting"
    );
}

/// Issue 2026-11-05-a-daemon-started-while-any-runner-lives-never-stops-the-sessions-its-predecessor-left-so-the-hub-keeps-them-running:
/// after a crash, relaunched runners start the daemon, so a live runner is
/// present at that start. A live runner spares its own session and no other.
///
/// The previous daemon left three `running` sessions. A's recorder died with
/// it. B's runner lives but has not reconnected. C's runner lives and its row
/// has no recording here, so only the pass over the rows decides it. The start
/// stops A, row and recording, and leaves B and C running; B is stopped once
/// its runner exits without reconnecting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_runner_spares_only_its_own_session() {
    let mut log = TestLog::new("live-runner");
    let host = Host::new().await;
    let (dead, live, row_only) = ("sess-runner-gone", "sess-runner-lives", "sess-row-only");
    host.previous_daemon_left(dead, &[]).await;
    host.previous_daemon_left(live, &[]).await;
    host.sessions()
        .insert(&SessionRecord::new(
            row_only,
            "running",
            "2026-11-03T06:00:00Z",
        ))
        .await
        .unwrap();
    let mut live_runner =
        KillOnDrop(std::process::Command::new("sleep").arg("120").spawn().unwrap());
    let row_only_runner =
        KillOnDrop(std::process::Command::new("sleep").arg("120").spawn().unwrap());
    let runners = HashMap::from([
        (live.to_string(), live_runner.0.id()),
        (row_only.to_string(), row_only_runner.0.id()),
    ]);

    let _daemon = host.restart_daemon_with_live_runners(Duration::from_millis(300), runners).await;
    let row_only_after_rows_pass = host.row(row_only).await;
    let dead_stopped = wait_until(Duration::from_secs(15), || async {
        host.row(dead).await.0 == "interrupted"
    })
    .await;
    // Past the grace, and a poll of the live sessions.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let (dead_row, live_row, row_only_row) = (
        host.row(dead).await,
        host.row(live).await,
        host.row(row_only).await,
    );
    let (dead_statuses, live_statuses) = (host.statuses(dead), host.statuses(live));
    log.write(format!(
        "while the runners live: dead row={dead_row:?} statuses={dead_statuses:?}; \
         live row={live_row:?} statuses={live_statuses:?}; \
         row-only after the rows pass={row_only_after_rows_pass:?} now={row_only_row:?}"
    ));
    assert!(
        dead_stopped,
        "the session whose recorder is gone is interrupted"
    );
    assert_eq!(dead_statuses.last(), Some(&SessionStatus::Interrupted));
    assert_eq!(
        live_statuses,
        vec![SessionStatus::Running],
        "the session whose runner lives is not stopped"
    );
    assert_eq!(live_row, ("running".to_string(), None));
    assert_eq!(
        row_only_after_rows_pass,
        ("running".to_string(), None),
        "the pass over the rows spares a row whose runner lives"
    );
    assert_eq!(row_only_row, ("running".to_string(), None));

    // B's runner exits without reconnecting: now B is stopped.
    live_runner.0.kill().unwrap();
    live_runner.0.wait().unwrap();
    let live_stopped = wait_until(Duration::from_secs(15), || async {
        host.row(live).await.0 == "interrupted"
    })
    .await;
    let live_statuses = host.statuses(live);
    log.write(format!(
        "after the runner exited: statuses={live_statuses:?}"
    ));
    assert!(
        live_stopped,
        "a session whose runner is gone is interrupted"
    );
    assert_eq!(live_statuses.last(), Some(&SessionStatus::Interrupted));
}
