// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M3 (Q4, decided A, 2026-11-18): the tray's own feed and polls are marked
//! as tray traffic so the daemon does not count them as activity, and the
//! tray never starts a daemon that idled out
//! (specs/Auto-Daemonization.md §_Activity and idle shutdown_, "Tier 1").
//!
//! Mocks, and why: the daemon's REST endpoint is a tiny loopback HTTP server
//! that records the head of every request it receives and answers the two tray
//! endpoints with a valid frame. A real daemon is exercised against the tag's
//! receiving side by `crates/ah-cli/tests/stl_m3_tray_idle_e2e.rs`; here the
//! sender is under test, so the sender is the real one: the real feed threads,
//! the real PID-file discovery and real TCP connections. The PID file is a
//! real file in a scratch directory.

#![cfg(unix)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ah_rest_api_contract::tray_traffic::{
    TRAY_ACTIVITY_PATH, TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE, TRAY_FEEDBACK_PATH,
    TRAY_FLEET_BALANCE_PATH, TRAY_FLEET_EVENTS_PATH,
};
use ah_server::pidfile::{DaemonPidFile, RestEndpoint, write_pid_file_atomic};

/// A loopback server that records each request's head and answers it.
struct RecordingServer {
    port: u16,
    heads: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl RecordingServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (recorded, counted, stopped) = (
            Arc::clone(&heads),
            Arc::clone(&connections),
            Arc::clone(&stop),
        );
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let Ok((mut socket, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                counted.fetch_add(1, Ordering::SeqCst);
                socket.set_nonblocking(false).expect("blocking");
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match socket.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&buf[..read]),
                    }
                }
                let head = String::from_utf8_lossy(&request).into_owned();
                let (content_type, body) = if head.contains(TRAY_ACTIVITY_PATH) {
                    (
                        "text/event-stream",
                        "data: {\"activeAgents\":0,\"tokensPerSec\":0.0,\
                         \"targetTokensPerSec\":0.0}\n\n"
                            .to_owned(),
                    )
                } else {
                    (
                        "application/json",
                        r#"{"channel":"tray","items":[]}"#.to_owned(),
                    )
                };
                recorded.lock().expect("heads").push(head);
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            port,
            heads,
            connections,
            stop,
        }
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("heads").clone()
    }
}

impl Drop for RecordingServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn write_daemon_pid_file(path: &Path, pid: u32, port: u16) {
    write_pid_file_atomic(
        path,
        &DaemonPidFile {
            pid,
            version: "test".to_owned(),
            started_at: "2026-11-19T00:00:00Z".to_owned(),
            control_sock: path.with_extension("sock"),
            rest: Some(RestEndpoint {
                host: "127.0.0.1".to_owned(),
                port,
            }),
            ..DaemonPidFile::default()
        },
    )
    .expect("write the PID file");
}

/// The first line of `head` is `GET <path> ...`; does it carry the tray tag?
fn has_tray_tag(head: &str) -> bool {
    head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case(TRAY_CLIENT_HEADER)
                && value.trim() == TRAY_CLIENT_VALUE
        })
    })
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[test]
fn test_tray_marks_its_feed_and_polls_as_tray_traffic() {
    let dir = tempfile::tempdir().expect("scratch dir");
    let pid_file = dir.path().join("server.pid");
    let server = RecordingServer::start();
    write_daemon_pid_file(&pid_file, std::process::id(), server.port);

    let (tx, _rx) = mpsc::channel();
    let _activity = ah_background::activity_feed::spawn_activity_feed(pid_file.clone(), tx)
        .expect("spawn the activity feed");
    let (tx, _updates) = mpsc::channel();
    let _feedback = ah_background::activity_feed::spawn_feedback_feed(
        pid_file.clone(),
        dir.path().join("announced.json"),
        tx,
        |_| {},
    )
    .expect("spawn the feedback feed");

    let both_seen = |server: &RecordingServer| {
        let heads = server.heads();
        heads.iter().any(|head| head.contains(TRAY_ACTIVITY_PATH))
            && heads.iter().any(|head| head.contains(TRAY_FEEDBACK_PATH))
    };
    assert!(
        wait_until(Duration::from_secs(10), || both_seen(&server)),
        "the tray requests its activity stream and its feedback poll; saw {:?}",
        server.heads()
    );
    for head in server.heads() {
        assert!(
            has_tray_tag(&head),
            "every request the tray makes carries `{TRAY_CLIENT_HEADER}: {TRAY_CLIENT_VALUE}`; \
             this one did not:\n{head}"
        );
        // The daemon honours the tag on four reads (Auto-Daemonization.md,
        // Tray traffic, amended 2026-12-07): the activity stream, the
        // feedback poll, and the fleet popup's balance snapshot and event
        // stream, which the popup reads once STL-M14 wires it.
        let target = head.split_whitespace().nth(1).unwrap_or_default();
        let path = target.split('?').next().unwrap_or_default();
        assert!(
            head.starts_with("GET ")
                && (target == TRAY_ACTIVITY_PATH
                    || target == format!("{TRAY_FEEDBACK_PATH}?channel=tray")
                    || path == TRAY_FLEET_BALANCE_PATH
                    || target == TRAY_FLEET_EVENTS_PATH),
            "the tray makes only the four read-only requests the daemon honours the tag on: \
             {head}"
        );
    }
}

#[test]
fn test_tray_never_starts_the_daemon_for_its_feed() {
    // The daemon idled out: its PID file is gone (a clean exit removes it), or
    // names a process that no longer exists (a crash). The tray's discovery
    // loop runs for longer than one of its own intervals (5 s) and must make
    // no connection and leave no PID file behind: the Background Process never
    // starts the daemon for its feed (Auto-Daemonization.md, "Tier 1").
    let dir = tempfile::tempdir().expect("scratch dir");
    let pid_file = dir.path().join("server.pid");
    let server = RecordingServer::start();

    // A dead pid: a child that has already exited and been reaped.
    let mut child = std::process::Command::new("true").spawn().expect("spawn true");
    let dead_pid = child.id();
    child.wait().expect("reap");

    let (activity_tx, activity_rx) = mpsc::channel();
    let _activity =
        ah_background::activity_feed::spawn_activity_feed(pid_file.clone(), activity_tx)
            .expect("spawn the activity feed");
    let (feedback_tx, _feedback_rx) = mpsc::channel();
    let _feedback = ah_background::activity_feed::spawn_feedback_feed(
        pid_file.clone(),
        dir.path().join("announced.json"),
        feedback_tx,
        |_| {},
    )
    .expect("spawn the feedback feed");

    // No PID file at all, then a stale one, each across a discovery interval.
    std::thread::sleep(Duration::from_secs(6));
    write_daemon_pid_file(&pid_file, dead_pid, server.port);
    std::thread::sleep(Duration::from_secs(6));

    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        0,
        "with no running daemon the tray connects to nothing: {:?}",
        server.heads()
    );
    assert!(
        activity_rx.try_recv().is_err(),
        "no activity frame without a daemon"
    );
    let record = ah_server::pidfile::read_pid_file_opt(&pid_file)
        .expect("the PID file is readable")
        .expect("the stale PID file is still there");
    assert_eq!(
        record.pid, dead_pid,
        "the tray did not start a daemon: the PID file is still the test's stale one"
    );
}
