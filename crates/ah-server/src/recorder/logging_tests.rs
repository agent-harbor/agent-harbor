// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's key events are logged (`specs/Auto-Daemonization.md`
//! § AHR streaming upstream, "Logged events"): each session the startup
//! reconciliation stops, and each recorder or control link that registers,
//! with whether it reconnects to a session this daemon already knows.
//!
//! Each test captures its own thread's tracing output (the tests run on a
//! current-thread runtime), writes it to a log file, and prints the file's path
//! and size only on failure.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::task_manager_wire::{RegisterSessionPayload, TaskManagerMessage};
use ah_ipc::IpcListener;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use tokio::io::AsyncWriteExt;

use super::RecordingAggregator;

/// A working directory a session's events name; never logged.
const WORKDIR: &str = "/home/operator/secret-checkout";

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

struct TestLog {
    path: PathBuf,
    captured: Captured,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-recorder-logging-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            captured,
            _guard: guard,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.captured.0.lock().expect("captured logs")).into_owned()
    }

    fn lines(&self, level: &str, message: &str) -> Vec<String> {
        let level = format!(" {level} ");
        self.text()
            .lines()
            .filter(|line| line.contains(&level) && line.contains(message))
            .map(str::to_string)
            .collect()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.path, self.text());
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

fn assert_fields(line: &str, fields: &[&str]) {
    for field in fields {
        assert!(line.contains(field), "{field} missing from: {line}");
    }
}

/// A recording left running by a previous daemon, whose events name its
/// working directory.
fn leave_running(recordings: &std::path::Path, session_id: &str) {
    let before = RecordingAggregator::new(recordings.to_path_buf());
    before.write_event(
        session_id,
        &SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            WORKDIR.to_string(),
            None,
            1,
        ),
    );
    before.write_event(session_id, &SessionEvent::status(SessionStatus::Running, 2));
    before.registry().flush_session(session_id);
}

/// The startup pass logs each session it stops, with the reason, besides the
/// count.
#[tokio::test(flavor = "current_thread")]
async fn the_startup_pass_logs_each_session_it_stops() {
    let log = TestLog::new("startup-pass");
    let tmp = tempfile::tempdir().unwrap();
    leave_running(tmp.path(), "sess-left-a");
    leave_running(tmp.path(), "sess-left-b");

    let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
        tmp.path().to_path_buf(),
        Duration::ZERO,
    );
    assert_eq!(
        restarted.mark_stale_recordings_interrupted_for_tests().await,
        2
    );

    let stopped = log.lines("INFO", "event=\"daemon_startup_session_marked_stale\"");
    assert_eq!(stopped.len(), 2, "one line per session: {stopped:?}");
    for (line, session_id) in stopped.iter().zip(["sess-left-a", "sess-left-b"]) {
        assert_fields(
            line,
            &[
                &format!("session_id={session_id}"),
                "pass=\"recordings\"",
                "reason=\"no active connection after the startup grace\"",
            ],
        );
    }
    assert!(
        !log.text().contains(WORKDIR),
        "the log names the working directory"
    );
}

async fn register_session(socket: &std::path::Path, session_id: &str, last_event_seq: u64) {
    let mut client = ah_ipc::connect(socket).await.unwrap();
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq,
    })
    .write_to(&mut client)
    .await
    .unwrap();
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Running,
        last_event_seq + 1,
    ))
    .write_to(&mut client)
    .await
    .unwrap();
    client.shutdown().await.ok();
}

/// A recorder's registration is logged once per connection: the first one of
/// a new session as a new connection, a second one as a reconnection, and the
/// first one of a session a previous daemon left as a reconnection to it.
#[tokio::test(flavor = "current_thread")]
async fn a_recorder_registration_is_logged_with_whether_it_reconnects() {
    let log = TestLog::new("recorder-registration");
    let tmp = tempfile::tempdir().unwrap();
    leave_running(tmp.path(), "sess-survivor");
    let agg = RecordingAggregator::with_disconnect_grace_for_tests(
        tmp.path().to_path_buf(),
        Duration::from_secs(60),
    );
    let socket = tmp.path().join("agg.sock");
    let mut listener = IpcListener::bind(&socket).unwrap();
    let served = agg.clone();
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            served.handle_connection_from(stream, peer).await.unwrap();
        }
    });

    register_session(&socket, "sess-new", 0).await;
    register_session(&socket, "sess-new", 1).await;
    register_session(&socket, "sess-survivor", 2).await;
    tokio::time::timeout(Duration::from_secs(10), server).await.unwrap().unwrap();

    let registered = log.lines("INFO", "event=\"local_session_registered\"");
    assert_eq!(registered.len(), 1, "one new connection: {registered:?}");
    assert_fields(
        &registered[0],
        &[
            "session_id=sess-new",
            "kind=\"event_producer\"",
            "reconnect=false",
            "previous_daemon=false",
        ],
    );
    let reconnected = log.lines("INFO", "event=\"recorder_reconnected\"");
    assert_eq!(reconnected.len(), 2, "two reconnections: {reconnected:?}");
    assert_fields(
        &reconnected[0],
        &[
            "session_id=sess-new",
            "kind=\"event_producer\"",
            "reconnect=true",
            "previous_daemon=false",
        ],
    );
    assert_fields(
        &reconnected[1],
        &[
            "session_id=sess-survivor",
            "reconnect=true",
            "previous_daemon=true",
        ],
    );
    assert!(
        !log.text().contains(WORKDIR),
        "the log names the working directory"
    );
}

/// A session's status reaching this daemon before its recorder's first
/// connection (a status frame on its control link) does not make that first
/// connection a reconnection: only an earlier connection does.
#[tokio::test(flavor = "current_thread")]
async fn a_status_seen_before_the_first_connection_is_not_a_reconnection() {
    let log = TestLog::new("status-before-connection");
    let tmp = tempfile::tempdir().unwrap();
    let agg = RecordingAggregator::with_disconnect_grace_for_tests(
        tmp.path().to_path_buf(),
        Duration::from_secs(60),
    );
    agg.write_event(
        "sess-early",
        &SessionEvent::status(SessionStatus::Running, 1),
    );
    let socket = tmp.path().join("agg.sock");
    let mut listener = IpcListener::bind(&socket).unwrap();
    let served = agg.clone();
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept_with_peer().await.unwrap();
        served.handle_connection_from(stream, peer).await.unwrap();
    });

    register_session(&socket, "sess-early", 1).await;
    tokio::time::timeout(Duration::from_secs(10), server).await.unwrap().unwrap();

    let registered = log.lines("INFO", "event=\"local_session_registered\"");
    assert_eq!(registered.len(), 1, "a first connection: {registered:?}");
    assert_fields(
        &registered[0],
        &[
            "session_id=sess-early",
            "kind=\"event_producer\"",
            "reconnect=false",
        ],
    );
    assert!(log.lines("INFO", "event=\"recorder_reconnected\"").is_empty());
}

/// A control link's registration is logged once per connection, the second
/// one as a reconnection.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_control_link_registration_is_logged_with_whether_it_reconnects() {
    let log = TestLog::new("control-registration");
    let tmp = tempfile::tempdir().unwrap();
    let agg = RecordingAggregator::new(tmp.path().to_path_buf());
    let socket = tmp.path().join("agg.sock");
    let mut listener = IpcListener::bind(&socket).unwrap();
    let served = agg.clone();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            served.handle_connection_from(stream, peer).await.unwrap();
        }
    });
    let capability = ah_core::recorder_control::RecorderControlCapability::mint();
    for _ in 0..2 {
        let mut client = ah_ipc::connect(&socket).await.unwrap();
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                "sess-control",
                None,
                &capability,
            ),
        )
        .write_to(&mut client)
        .await
        .unwrap();
        assert_eq!(
            TaskManagerMessage::read_from(&mut client).await.unwrap(),
            TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            )
        );
        client.shutdown().await.ok();
    }
    tokio::time::timeout(Duration::from_secs(10), server).await.unwrap().unwrap();

    let registered = log.lines("INFO", "event=\"local_session_registered\"");
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_fields(
        &registered[0],
        &[
            "session_id=sess-control",
            "kind=\"control_link\"",
            "reconnect=false",
        ],
    );
    let reconnected = log.lines("INFO", "event=\"recorder_reconnected\"");
    assert_eq!(reconnected.len(), 1, "{reconnected:?}");
    assert_fields(
        &reconnected[0],
        &[
            "session_id=sess-control",
            "kind=\"control_link\"",
            "reconnect=true",
        ],
    );
}

/// A recorder's control link registers in the session's connection
/// bookkeeping too, and it usually registers first: it reconnects within
/// seconds, an idle event producer only with its next event. The event
/// producer's first connection is still logged as a new one.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_control_link_registered_first_does_not_make_the_producer_a_reconnection() {
    let log = TestLog::new("control-then-producer");
    let tmp = tempfile::tempdir().unwrap();
    let agg = RecordingAggregator::with_disconnect_grace_for_tests(
        tmp.path().to_path_buf(),
        Duration::from_secs(60),
    );
    let socket = tmp.path().join("agg.sock");
    let mut listener = IpcListener::bind(&socket).unwrap();
    let served = agg.clone();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            served.handle_connection_from(stream, peer).await.unwrap();
        }
    });
    let capability = ah_core::recorder_control::RecorderControlCapability::mint();
    let mut control = ah_ipc::connect(&socket).await.unwrap();
    TaskManagerMessage::RegisterRecorderControl(
        ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
            "sess-linked",
            None,
            &capability,
        ),
    )
    .write_to(&mut control)
    .await
    .unwrap();
    assert_eq!(
        TaskManagerMessage::read_from(&mut control).await.unwrap(),
        TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
        )
    );
    control.shutdown().await.ok();
    register_session(&socket, "sess-linked", 0).await;
    tokio::time::timeout(Duration::from_secs(10), server).await.unwrap().unwrap();

    let registered = log.lines("INFO", "event=\"local_session_registered\"");
    assert_eq!(
        registered.len(),
        2,
        "the control link and the producer are each new: {registered:?}"
    );
    assert_fields(
        &registered[0],
        &[
            "session_id=sess-linked",
            "kind=\"control_link\"",
            "reconnect=false",
        ],
    );
    assert_fields(
        &registered[1],
        &[
            "session_id=sess-linked",
            "kind=\"event_producer\"",
            "reconnect=false",
            "previous_daemon=false",
        ],
    );
    assert!(log.lines("INFO", "event=\"recorder_reconnected\"").is_empty());
}

/// A recorder returning to a session the daemon's start stopped revives it,
/// and the revival is logged with the session.
#[tokio::test(flavor = "current_thread")]
async fn a_revival_after_a_restart_is_logged() {
    let log = TestLog::new("revival");
    let tmp = tempfile::tempdir().unwrap();
    leave_running(tmp.path(), "sess-revived");
    let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
        tmp.path().to_path_buf(),
        Duration::from_secs(60),
    );
    assert_eq!(
        restarted.mark_stale_recordings_interrupted_for_tests().await,
        1
    );
    assert!(log.lines("INFO", "event=\"daemon_restart_session_adopted\"").is_empty());

    let socket = tmp.path().join("agg.sock");
    let mut listener = IpcListener::bind(&socket).unwrap();
    let served = restarted.clone();
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept_with_peer().await.unwrap();
        served.handle_connection_from(stream, peer).await.unwrap();
    });
    register_session(&socket, "sess-revived", 2).await;
    tokio::time::timeout(Duration::from_secs(10), server).await.unwrap().unwrap();

    let adopted = log.lines("INFO", "event=\"daemon_restart_session_adopted\"");
    assert_eq!(adopted.len(), 1, "one revival: {adopted:?}");
    assert_fields(&adopted[0], &["session_id=sess-revived", "stopped_ms_ago="]);
    assert!(
        !log.text().contains(WORKDIR),
        "the log names the working directory"
    );
}

/// A session's status change is logged once as `local_session_status_changed`
/// with the new and the previous status (specs/Fleet-Observability.md § 3.2);
/// the same status recorded again is not a change, and a status the daemon
/// only seeds for a session it adopts (`record_session_status_if_unknown`) is
/// not logged as one.
#[tokio::test(flavor = "current_thread")]
async fn a_status_change_is_logged_once_with_the_previous_status() {
    let log = TestLog::new("status-changed");
    let tmp = tempfile::tempdir().unwrap();
    let agg = RecordingAggregator::new(tmp.path().to_path_buf());

    agg.record_session_status_if_unknown("sess-a", SessionStatus::Running);
    agg.record_session_status("sess-b", SessionStatus::Running);
    agg.record_session_status("sess-b", SessionStatus::Running);
    agg.record_session_status("sess-b", SessionStatus::Completed);

    let changes = log.lines("INFO", "event=\"local_session_status_changed\"");
    assert_eq!(changes.len(), 2, "{}", log.text());
    assert_fields(
        &changes[0],
        &[
            "session_id=sess-b",
            "status=running",
            "previous_status=not reported",
        ],
    );
    assert_fields(
        &changes[1],
        &[
            "session_id=sess-b",
            "status=completed",
            "previous_status=running",
        ],
    );
}
