// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tray activity feed from the running daemon.
//!
//! The daemon serves `GET /api/v1/metrics/tokens` as Server-Sent Events, one
//! camelCase `TrayActivity` JSON frame every two seconds, on the loopback
//! REST endpoint it records in its PID file. Tier 1 reads that stream only
//! while the daemon is already running: it never starts the daemon for the
//! tray (specs/Auto-Daemonization.md, "Tier 1"). While the daemon is asleep
//! the tray shows its static icon.
//!
//! The reader is a small blocking HTTP/1.1 client over `std::net`, so the
//! resident launcher takes on no HTTP stack for one local stream.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use ah_rest_api_contract::tray_traffic::{
    TRAY_ACTIVITY_PATH, TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE,
};
use anyhow::{Context, anyhow, bail};
use serde::Deserialize;

use crate::{
    tray::TrayUpdate,
    tray_activity::{ExecutorActivity, TrayActivity},
    tray_feedback::{FeedbackEntry, parse_tray_feedback_feed},
};

/// How often to look for a daemon while none is running.
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);
/// Pause before reconnecting after the stream ends.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
/// Back off further when the endpoint refuses us (authentication on, or a
/// daemon without the tray aggregator).
const REFUSED_DELAY: Duration = Duration::from_secs(60);
/// The daemon sends a keep-alive every 15s; silence well past that means the
/// connection is gone.
const READ_TIMEOUT: Duration = Duration::from_secs(45);
const TOKENS_PATH: &str = TRAY_ACTIVITY_PATH;

/// Wire shape of one frame (`crates/ah-rest-server/src/tray_metrics.rs`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireActivity {
    active_agents: u32,
    tokens_per_sec: f64,
    target_tokens_per_sec: f64,
    #[serde(default)]
    idle_since_ms: Option<u64>,
    #[serde(default)]
    rate_history: Option<Vec<f64>>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    degraded: Option<bool>,
    #[serde(default)]
    executors: Option<Vec<WireExecutor>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireExecutor {
    device_name: String,
    active_agents: u32,
    tokens_per_sec: f64,
    online: bool,
}

/// Parse one `data:` payload.
pub fn parse_activity(json: &str) -> anyhow::Result<TrayActivity> {
    let wire: WireActivity =
        serde_json::from_str(json).context("tray activity frame is not valid JSON")?;
    Ok(TrayActivity {
        active_agents: wire.active_agents,
        tokens_per_sec: wire.tokens_per_sec,
        target_tokens_per_sec: wire.target_tokens_per_sec,
        idle_since_ms: wire.idle_since_ms,
        rate_history: wire.rate_history.unwrap_or_default(),
        // An unknown or absent scope is local, as older daemons send.
        fleet: wire.scope.as_deref() == Some("fleet"),
        degraded: wire.degraded.unwrap_or(false),
        executors: wire
            .executors
            .unwrap_or_default()
            .into_iter()
            .map(|executor| ExecutorActivity {
                device_name: executor.device_name,
                active_agents: executor.active_agents,
                tokens_per_sec: executor.tokens_per_sec,
                online: executor.online,
            })
            .collect(),
    })
}

/// The running daemon's REST endpoint, or `None` when no daemon is running.
/// Reads the PID file only; never starts anything.
pub fn running_daemon_rest_endpoint(pid_file: &Path) -> Option<(String, u16)> {
    let record = ah_server::pidfile::read_pid_file_opt(pid_file).ok().flatten()?;
    if !ah_server::pidfile::daemon_is_running(pid_file, record.pid) {
        return None;
    }
    let rest = record.rest?;
    ensure_loopback(&rest.host).ok()?;
    Some((rest.host, rest.port))
}

/// Follow the daemon's activity feed for as long as `updates` has a
/// receiver, sending `Activity(None)` whenever the daemon goes away.
pub fn spawn_activity_feed(
    pid_file: PathBuf,
    updates: mpsc::Sender<TrayUpdate>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("ah-background-activity-feed".to_owned())
        .spawn(move || run_activity_feed(&pid_file, &updates))
}

fn run_activity_feed(pid_file: &Path, updates: &mpsc::Sender<TrayUpdate>) {
    let mut showing_activity = false;
    loop {
        let delay = match running_daemon_rest_endpoint(pid_file) {
            None => DISCOVERY_INTERVAL,
            Some((host, port)) => {
                let result = stream_activity(&host, port, |activity| {
                    showing_activity = true;
                    updates.send(TrayUpdate::Activity(Some(activity))).is_ok()
                });
                match result {
                    Ok(()) => RECONNECT_DELAY,
                    Err(FeedError::Refused(reason)) => {
                        crate::write_diagnostic(format_args!(
                            "ah-background tray feed unavailable: {reason}"
                        ));
                        REFUSED_DELAY
                    }
                    Err(FeedError::Io(err)) => {
                        if showing_activity {
                            crate::write_diagnostic(format_args!(
                                "ah-background tray feed disconnected: {err:#}"
                            ));
                        }
                        RECONNECT_DELAY
                    }
                }
            }
        };
        if showing_activity {
            showing_activity = false;
            if updates.send(TrayUpdate::Activity(None)).is_err() {
                return;
            }
        }
        std::thread::sleep(delay);
    }
}

#[derive(Debug)]
enum FeedError {
    /// The endpoint answered, but not with a stream we can use.
    Refused(String),
    Io(anyhow::Error),
}

impl From<anyhow::Error> for FeedError {
    fn from(err: anyhow::Error) -> Self {
        Self::Io(err)
    }
}

impl From<std::io::Error> for FeedError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.into())
    }
}

/// `GET path` on the local daemon; returns the body once the response is a
/// 200 of the `accept`ed content type.
fn open_get(
    host: &str,
    port: u16,
    path: &str,
    accept: &str,
) -> Result<Box<dyn BufRead>, FeedError> {
    let address = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| anyhow!("no address for {host}:{port}"))?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: {accept}\r\n\
         Cache-Control: no-cache\r\n{TRAY_CLIENT_HEADER}: {TRAY_CLIENT_VALUE}\r\n\
         Connection: close\r\n\r\n"
    )?;

    let mut reader = BufReader::new(stream);
    let chunked = read_response_head(&mut reader, accept)?;
    Ok(if chunked {
        Box::new(BufReader::new(ChunkedReader::new(reader)))
    } else {
        Box::new(reader)
    })
}

/// Read frames until the stream ends or `on_activity` returns false.
fn stream_activity(
    host: &str,
    port: u16,
    mut on_activity: impl FnMut(TrayActivity) -> bool,
) -> Result<(), FeedError> {
    let body = open_get(host, port, TOKENS_PATH, "text/event-stream")?;
    read_events(body, |data| match parse_activity(data) {
        Ok(activity) => on_activity(activity),
        // A malformed frame is skipped, not fatal: the next one replaces it.
        Err(_) => true,
    })?;
    Ok(())
}

/// Consume the status line and headers; returns whether the body is chunked.
fn read_response_head(reader: &mut impl BufRead, accept: &str) -> Result<bool, FeedError> {
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| anyhow!("malformed HTTP status line {status_line:?}"))?;
    let mut chunked = false;
    let mut expected_type = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim().to_ascii_lowercase();
            match name.trim().to_ascii_lowercase().as_str() {
                "transfer-encoding" => chunked = value.contains("chunked"),
                "content-type" => expected_type = value.starts_with(accept),
                _ => {}
            }
        }
    }
    if status != 200 {
        return Err(FeedError::Refused(format!("HTTP {status}")));
    }
    if !expected_type {
        return Err(FeedError::Refused(format!("response is not {accept}")));
    }
    Ok(chunked)
}

/// How often the tray's feedback deliveries are refreshed while the daemon
/// runs (the Electron tray polled at the same rate).
const FEEDBACK_POLL_INTERVAL: Duration = Duration::from_secs(5);
const FEEDBACK_PATH: &str = "/api/v1/feedback-deliveries?channel=tray";

/// Fetch the tray's feedback deliveries once.
fn fetch_tray_feedback(host: &str, port: u16) -> Result<Vec<FeedbackEntry>, FeedError> {
    let mut body = open_get(host, port, FEEDBACK_PATH, "application/json")?;
    let mut json = String::new();
    body.read_to_string(&mut json)?;
    Ok(parse_tray_feedback_feed(&json)?)
}

/// Most request ids the announced-requests record keeps; the oldest go first.
const ANNOUNCED_RECORD_LIMIT: usize = 500;

/// The feedback requests this machine's tray has already announced, kept in a
/// file so a daemon restart or a Tier 1 restart does not announce them again
/// (operator decision Q18 of 2026-11-18: remember announced request ids and
/// announce only new ones).
struct AnnouncedRequests {
    path: PathBuf,
    ids: Vec<String>,
}

impl AnnouncedRequests {
    /// Load the record at `path`; a missing or unreadable file is an empty
    /// record (the worst case is one repeated announcement).
    fn load(path: PathBuf) -> Self {
        let ids = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<Vec<String>>(&text).unwrap_or_else(|err| {
                crate::write_diagnostic(format_args!(
                    "ah-background announced-requests record {} is unreadable: {err}",
                    path.display()
                ));
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Self { path, ids }
    }

    /// The live requests of `entries` not announced before. They are recorded
    /// (and the record saved) before the caller announces them, so a crash
    /// between the two loses an announcement rather than repeating one.
    fn take_new(&mut self, entries: &[FeedbackEntry]) -> Vec<FeedbackEntry> {
        let new: Vec<FeedbackEntry> = entries
            .iter()
            .filter(|entry| entry.live && !self.ids.contains(&entry.feedback_id))
            .cloned()
            .collect();
        if new.is_empty() {
            return new;
        }
        self.ids.extend(new.iter().map(|entry| entry.feedback_id.clone()));
        let excess = self.ids.len().saturating_sub(ANNOUNCED_RECORD_LIMIT);
        self.ids.drain(..excess);
        if let Err(err) = self.save() {
            crate::write_diagnostic(format_args!(
                "ah-background could not save {}: {err:#}",
                self.path.display()
            ));
        }
        new
    }

    fn save(&self) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(&self.ids)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// Keep the tray's feedback requests current while the daemon runs: the menu
/// gets every change, and `notify` is called for each request not announced
/// before, per the record at `announced_path` (which outlives this process).
/// The list empties when the daemon goes away.
pub fn spawn_feedback_feed(
    pid_file: PathBuf,
    announced_path: PathBuf,
    updates: mpsc::Sender<TrayUpdate>,
    notify: impl Fn(&FeedbackEntry) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("ah-background-feedback-feed".to_owned())
        .spawn(move || {
            let mut announced = AnnouncedRequests::load(announced_path);
            let mut entries: Vec<FeedbackEntry> = Vec::new();
            loop {
                let next = match running_daemon_rest_endpoint(&pid_file) {
                    None => Some(Vec::new()),
                    Some((host, port)) => match fetch_tray_feedback(&host, port) {
                        Ok(next) => Some(next),
                        Err(FeedError::Refused(reason)) => {
                            crate::write_diagnostic(format_args!(
                                "ah-background tray feedback feed unavailable: {reason}"
                            ));
                            None
                        }
                        // A transient failure keeps what the menu shows.
                        Err(FeedError::Io(_)) => None,
                    },
                };
                if let Some(next) = next {
                    if next != entries {
                        for entry in announced.take_new(&next) {
                            notify(&entry);
                        }
                        entries = next;
                        if updates.send(TrayUpdate::Feedback(entries.clone())).is_err() {
                            return;
                        }
                    }
                }
                std::thread::sleep(FEEDBACK_POLL_INTERVAL);
            }
        })
}

/// Dispatch each SSE event's `data` to `on_data` until EOF or it returns
/// false. Comment lines (keep-alives) and other fields are ignored.
fn read_events(
    mut reader: impl BufRead,
    mut on_data: impl FnMut(&str) -> bool,
) -> anyhow::Result<()> {
    let mut data = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let field = line.trim_end_matches(['\r', '\n']);
        if field.is_empty() {
            if !data.is_empty() {
                let keep_going = on_data(&data);
                data.clear();
                if !keep_going {
                    return Ok(());
                }
            }
            continue;
        }
        if let Some(value) = field.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
}

/// Decodes an HTTP/1.1 chunked body.
struct ChunkedReader<R> {
    inner: R,
    remaining: usize,
    done: bool,
}

impl<R: BufRead> ChunkedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            remaining: 0,
            done: false,
        }
    }

    fn start_chunk(&mut self) -> std::io::Result<()> {
        let mut size_line = String::new();
        if self.inner.read_line(&mut size_line)? == 0 {
            self.done = true;
            return Ok(());
        }
        let size_text = size_line.trim().split(';').next().unwrap_or_default();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("bad chunk size {size_text:?}"),
            )
        })?;
        if size == 0 {
            self.done = true;
        }
        self.remaining = size;
        Ok(())
    }
}

impl<R: BufRead> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.remaining == 0 && !self.done {
            self.start_chunk()?;
        }
        if self.done {
            return Ok(0);
        }
        let limit = buf.len().min(self.remaining);
        let read = self.inner.read(&mut buf[..limit])?;
        if read == 0 {
            self.done = true;
            return Ok(0);
        }
        self.remaining -= read;
        if self.remaining == 0 {
            // Each chunk ends with CRLF.
            let mut crlf = [0u8; 2];
            self.inner.read_exact(&mut crlf)?;
        }
        Ok(read)
    }
}

/// Fail fast on a `host` that is not loopback: the PID file only ever names
/// the local daemon, and the tray must not be pointed elsewhere.
pub fn ensure_loopback(host: &str) -> anyhow::Result<()> {
    let is_loopback =
        host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !is_loopback {
        bail!("the tray feed only reads a local daemon, not {host}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{io::Cursor, net::TcpListener};

    use super::*;

    #[test]
    fn parses_local_and_fleet_frames() {
        let local = parse_activity(
            r#"{"activeAgents":1,"tokensPerSec":3.3,"targetTokensPerSec":0,"rateHistory":[1.0,2.0],"scope":"local"}"#,
        )
        .expect("local frame");
        assert_eq!(local.active_agents, 1);
        assert_eq!(local.rate_history, vec![1.0, 2.0]);
        assert!(!local.fleet);

        let idle = parse_activity(r#"{"activeAgents":0,"tokensPerSec":0,"targetTokensPerSec":120,"idleSinceMs":1800000000000}"#)
            .expect("idle frame without scope");
        assert_eq!(idle.idle_since_ms, Some(1_800_000_000_000));
        assert!(!idle.fleet);

        let fleet = parse_activity(
            r#"{"activeAgents":12,"tokensPerSec":3400,"targetTokensPerSec":3864,"scope":"fleet","degraded":true,
                "executors":[{"deviceName":"laptop","activeAgents":1,"tokensPerSec":300,"online":true}]}"#,
        )
        .expect("fleet frame");
        assert!(fleet.fleet && fleet.degraded);
        assert_eq!(fleet.executors[0].device_name, "laptop");

        assert!(parse_activity("{\"activeAgents\":").is_err());
    }

    #[test]
    fn reads_sse_events_and_skips_keepalives() {
        let stream = ": keep-alive\n\ndata: {\"a\":1}\n\nevent: x\ndata: line1\ndata: line2\n\n";
        let mut events = Vec::new();
        read_events(Cursor::new(stream), |data| {
            events.push(data.to_owned());
            true
        })
        .expect("events");
        assert_eq!(events, vec!["{\"a\":1}", "line1\nline2"]);
    }

    #[test]
    fn decodes_chunked_bodies() {
        let body = "8\r\ndata: x\n\r\n1;ext=1\r\n\n\r\n0\r\n\r\n";
        let mut decoded = String::new();
        ChunkedReader::new(Cursor::new(body))
            .read_to_string(&mut decoded)
            .expect("decode");
        assert_eq!(decoded, "data: x\n\n");
    }

    #[test]
    fn rejects_non_loopback_hosts() {
        assert!(ensure_loopback("127.0.0.1").is_ok());
        assert!(ensure_loopback("::1").is_ok());
        assert!(ensure_loopback("localhost").is_ok());
        assert!(ensure_loopback("10.0.0.5").is_err());
    }

    fn serve_once(response: String) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            // Read the WHOLE request before answering. One `read` returns one
            // segment, and closing a socket that still has unread data in its
            // receive buffer makes the kernel send RST rather than FIN -- which
            // the client reports as `Connection reset by peer` (os error 54 on
            // macOS, 104 on Linux) instead of reading the response it was
            // given. These requests are header-only, so the end of the headers
            // is the end of the request.
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&buf[..read]),
                }
            }
            let _ = socket.write_all(response.as_bytes());
            let _ = socket.flush();
        });
        port
    }

    #[test]
    fn streams_frames_from_a_chunked_event_stream() {
        let chunk = |text: &str| format!("{:x}\r\n{text}\r\n", text.len());
        let port = serve_once(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n\
             {}{}0\r\n\r\n",
            chunk(": keep-alive\n\n"),
            chunk("data: {\"activeAgents\":2,\"tokensPerSec\":50,\"targetTokensPerSec\":100}\n\n"),
        ));
        let mut frames = Vec::new();
        stream_activity("127.0.0.1", port, |activity| {
            frames.push(activity);
            true
        })
        .expect("stream");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].active_agents, 2);
    }

    #[test]
    fn an_unauthorized_endpoint_is_refused_not_retried_quickly() {
        let port = serve_once("HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n".to_owned());
        let result = stream_activity("127.0.0.1", port, |_| true);
        assert!(matches!(result, Err(FeedError::Refused(reason)) if reason == "HTTP 401"));
    }

    #[test]
    fn fetches_the_tray_feedback_list() {
        let body = r#"{"channel":"tray","items":[{"feedbackId":"f1","taskId":"t1","type":"question",
            "question":"Ship it?","status":"pending","delivery":{"channel":"tray","mode":"announcement",
            "needs":[],"unmet":[],"link":"http://127.0.0.1:3001/tasks/t1","state":"delivered",
            "deliveredAt":"2026-10-12T00:00:00Z"}}]}"#;
        let port = serve_once(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        ));
        let entries = fetch_tray_feedback("127.0.0.1", port).expect("feedback");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].question, "Ship it?");
    }

    #[test]
    fn missing_pid_file_means_no_daemon() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            running_daemon_rest_endpoint(&dir.path().join("server.pid")),
            None
        );
    }
}
