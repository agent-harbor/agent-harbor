// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M1, Q18 (decided A, 2026-11-18): a feedback request the tray already
//! announced is remembered across a daemon restart and a Tier 1 restart, and
//! only new requests are announced.
//!
//! Mocks: the daemon's REST endpoint is a tiny loopback HTTP server that
//! answers `GET /api/v1/feedback-deliveries?channel=tray` with a body the test
//! controls. The daemon itself is not started (it needs a database and takes
//! tens of seconds); the PID file, the record of announced requests, the TCP
//! connection and the feed thread are real. The notification itself is a
//! recording closure, because posting an OS notification needs a session.
//!
//! The feed polls every 5 seconds, so each test takes about 10 seconds.

#![cfg(unix)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ah_background::tray::TrayUpdate;
use ah_server::pidfile::{DaemonPidFile, RestEndpoint, write_pid_file_atomic};

fn delivery(id: &str, state: &str) -> String {
    format!(
        r#"{{"feedbackId":"{id}","taskId":"t1","type":"question","question":"Which layout for {id}?",
        "status":"pending","delivery":{{"channel":"tray","mode":"announcement","needs":[],"unmet":[],
        "link":"http://127.0.0.1:3001/tasks/t1?feedback={id}","state":"{state}",
        "deliveredAt":"2026-11-18T00:00:00Z"}}}}"#
    )
}

fn feed(items: &[String]) -> String {
    format!(r#"{{"channel":"tray","items":[{}]}}"#, items.join(","))
}

/// A loopback server that answers every request with the current body.
struct FeedServer {
    port: u16,
    body: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
}

impl FeedServer {
    fn start(initial: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let body = Arc::new(Mutex::new(initial));
        let stop = Arc::new(AtomicBool::new(false));
        let (served_body, stopped) = (Arc::clone(&body), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let Ok((mut socket, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                socket.set_nonblocking(false).expect("blocking");
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match socket.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&buf[..read]),
                    }
                }
                let body = served_body.lock().expect("body").clone();
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self { port, body, stop }
    }

    fn set(&self, body: String) {
        *self.body.lock().expect("body") = body;
    }
}

impl Drop for FeedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// A PID file naming this (live) process as a daemon whose REST endpoint is
/// `port`.
fn write_daemon_pid_file(path: &Path, port: u16) {
    write_pid_file_atomic(
        path,
        &DaemonPidFile {
            pid: std::process::id(),
            version: "test".to_owned(),
            started_at: "2026-11-18T00:00:00Z".to_owned(),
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

struct Run {
    announced: mpsc::Receiver<String>,
    updates: mpsc::Receiver<TrayUpdate>,
    handle: std::thread::JoinHandle<()>,
}

/// Start a feed as Tier 1 does at startup.
fn start_feed(pid_file: &Path, record: &Path) -> Run {
    let (update_tx, updates) = mpsc::channel();
    let (announced_tx, announced) = mpsc::channel();
    let handle = ah_background::activity_feed::spawn_feedback_feed(
        pid_file.to_path_buf(),
        record.to_path_buf(),
        update_tx,
        move |entry| {
            let _ = announced_tx.send(entry.feedback_id.clone());
        },
    )
    .expect("spawn the feedback feed");
    Run {
        announced,
        updates,
        handle,
    }
}

/// Ids announced within `window` (the feed's first poll is immediate; the
/// next is 5 seconds later).
fn announced_within(run: &Run, window: Duration) -> Vec<String> {
    let deadline = Instant::now() + window;
    let mut ids = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(id) = run.announced.recv_timeout(left) {
            ids.push(id);
        }
    }
    ids.sort();
    ids
}

fn wait_for_update(run: &Run, mut accept: impl FnMut(&[String]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(TrayUpdate::Feedback(entries)) = run.updates.recv_timeout(left) {
            let ids: Vec<String> = entries
                .iter()
                .filter(|entry| entry.live)
                .map(|entry| entry.feedback_id.clone())
                .collect();
            if accept(&ids) {
                return;
            }
        }
    }
    panic!("the feed did not reach the expected menu state in time");
}

fn scratch() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().expect("scratch dir");
    let pid_file = dir.path().join("server.pid");
    let record = dir.path().join("announced.json");
    (dir, pid_file, record)
}

#[test]
fn test_tray_does_not_renotify_seen_requests_after_restart() {
    // A Tier 1 restart: the first process announces f1; a second process
    // started afterwards finds f1 and f2 pending and announces only f2.
    let (_dir, pid_file, record) = scratch();
    let server = FeedServer::start(feed(&[delivery("f1", "delivered")]));
    write_daemon_pid_file(&pid_file, server.port);

    let first = start_feed(&pid_file, &record);
    assert_eq!(
        announced_within(&first, Duration::from_secs(3)),
        vec!["f1"],
        "a new request is announced once"
    );

    // Stop the first process's feed: dropping its receiver ends the thread
    // at the next menu change, which a withdrawal of f1 provides.
    let Run {
        updates, handle, ..
    } = first;
    drop(updates);
    server.set(feed(&[delivery("f1", "retracted")]));
    handle.join().expect("the first feed ends");

    // The restart: both requests are pending now.
    server.set(feed(&[
        delivery("f1", "delivered"),
        delivery("f2", "delivered"),
    ]));
    let second = start_feed(&pid_file, &record);
    assert_eq!(
        announced_within(&second, Duration::from_secs(3)),
        vec!["f2"],
        "only the request not announced before is announced after a restart"
    );
    // The menu still lists both: remembering suppresses the notification,
    // not the row.
    wait_for_update(&second, |ids| ids == ["f1", "f2"]);
}

#[test]
fn test_tray_does_not_renotify_seen_requests_after_daemon_restart() {
    // A daemon restart inside one Tier 1 process: the daemon goes away (the
    // feed empties) and comes back with the same pending request.
    let (_dir, pid_file, record) = scratch();
    let server = FeedServer::start(feed(&[delivery("f1", "delivered")]));
    write_daemon_pid_file(&pid_file, server.port);

    let run = start_feed(&pid_file, &record);
    assert_eq!(announced_within(&run, Duration::from_secs(3)), vec!["f1"]);

    std::fs::remove_file(&pid_file).expect("the daemon goes away");
    wait_for_update(&run, |ids| ids.is_empty());

    write_daemon_pid_file(&pid_file, server.port);
    wait_for_update(&run, |ids| ids == ["f1"]);
    assert_eq!(
        announced_within(&run, Duration::from_secs(1)),
        Vec::<String>::new(),
        "the same request is not announced again when the daemon returns"
    );
}
