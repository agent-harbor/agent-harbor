// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Self-Hosted-Fleet M15: fleet sessions in the local WebUI
//! (`specs/Self-Hosted-Fleet.md` §3.8).
//!
//! * `test_local_webui_lists_fleet_sessions` — the REST API the local WebUI
//!   reads, on a daemon federated with a hub, lists a session the hub placed
//!   on an enrolled executor, with its origin (server and executor) as the
//!   `agentHarbor.server` / `agentHarbor.executorId` labels; answers the
//!   session itself as the hub reports it; follows its status changes on the
//!   session's event stream; and does all of it from the coarse lifecycle
//!   index, raising nothing.
//! * `test_local_webui_terminal_attaches_fleet_session` — the terminal
//!   WebSocket the WebUI panel opens on the daemon drives that session's PTY
//!   through the daemon (interactive), or only shows it (read-only,
//!   `mode=observer`), and the session is raised to its full stream exactly
//!   while a panel is open.
//!
//! The browser half — the session list's origin badge and typing into the
//! terminal panel — is `webui/e2e-tests/shf-m15`
//! (`just test-shf-m15-webui-e2e`).
//!
//! Nothing is faked (`common/oss_hub_harness.rs`,
//! `common/fleet_executor_harness.rs`): a real `ah server start` hub process,
//! a real `ah server enrollment-agent` executor enrolled through
//! `ah login --bootstrap-token-file`, and a real `ah daemon serve` in this process for the
//! workstation (`common/workstation_harness.rs`). The session is created at
//! the hub directly (never through the daemon), so the daemon can only learn
//! of it from the hub. The only stand-in is the agent the executor runs. The
//! daemon reaches the hub through the recording proxy
//! (`crates/ah-server/tests/common/recording_proxy.rs`), which records each
//! request's path and credential scheme (never the credential); assertions
//! are made where things arrive: the hub's database, the executor's own
//! record of what reached the session's terminal, the proxy's record.
//!
//! Each test writes its own log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) in every failure message.

#[path = "common/fleet_executor_harness.rs"]
mod fleet_executor_harness;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;
#[path = "../../ah-server/tests/common/recording_proxy.rs"]
mod recording_proxy;
#[path = "common/workstation_harness.rs"]
mod workstation_harness;

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use fleet_executor_harness::{AGENT, RUN_TIMEOUT, enroll, placed_executor, wait_for_status};
use futures_util::{SinkExt, StreamExt};
use oss_hub_harness::{Hub, TestLog};
use recording_proxy::RecordingProxy;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use workstation_harness::{SERVER_NAME, Workstation};

const SUITE: &str = "fleet-webui-m15";

/// How long the daemon may take to see a hub change, or a terminal to paint.
const SEEN_TIMEOUT: Duration = Duration::from_secs(120);

/// The labels a fleet session's origin is listed as.
const SERVER_LABEL: &str = "agentHarbor.server";
const EXECUTOR_LABEL: &str = "agentHarbor.executorId";

/// Create a task at the hub itself (its REST API, its API key), placed on
/// `executor`, with no repository; returns its session.
async fn place_at_hub(
    hub: &Hub,
    executor: &str,
    prompt: &str,
    log: &mut TestLog,
) -> Result<String> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("{}/api/v1/tasks", hub.rest_base()))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .json(&serde_json::json!({
            "prompt": prompt,
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "agents": [{"type": AGENT, "version": "latest"}],
            "output": {"format": "text", "flavor": "native", "nonInteractive": true},
            "labels": {EXECUTOR_LABEL: executor},
        }))
        .send()
        .await
        .context("POST /api/v1/tasks at the hub")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("POST /api/v1/tasks at the hub: {status} {body}"));
    ensure!(
        status.is_success(),
        "the hub creates the task: {status} {body}; {}",
        log.context()
    );
    let response: serde_json::Value = serde_json::from_str(&body)?;
    response["session_ids"]
        .as_array()
        .or_else(|| response["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .with_context(|| format!("no session id in {response}; {}", log.context()))
}

/// `GET <rest><path>` at the daemon, as JSON.
async fn daemon_json(http: &reqwest::Client, rest: &str, path: &str) -> Result<serde_json::Value> {
    let response = http.get(format!("{rest}{path}")).send().await?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    ensure!(
        status.is_success(),
        "GET {path} at the daemon: {status} {body}"
    );
    Ok(serde_json::from_str(&body)?)
}

/// The listed session `session_id` of a `GET /api/v1/sessions` answer.
fn listed<'a>(list: &'a serde_json::Value, session_id: &str) -> Option<&'a serde_json::Value> {
    list["items"].as_array()?.iter().find(|item| item["id"] == session_id)
}

/// A session object's origin labels: `(server, executor)`.
fn origin_of(session: &serde_json::Value) -> (Option<&str>, Option<&str>) {
    let labels = &session["task"]["labels"];
    (
        labels[SERVER_LABEL].as_str(),
        labels[EXECUTOR_LABEL].as_str(),
    )
}

/// Wait until the daemon's session list shows `session_id` in `status`.
async fn wait_listed(
    http: &reqwest::Client,
    rest: &str,
    session_id: &str,
    status: &str,
    log: &mut TestLog,
) -> Result<serde_json::Value> {
    let deadline = Instant::now() + SEEN_TIMEOUT;
    let mut last = serde_json::Value::Null;
    while Instant::now() < deadline {
        let list = daemon_json(http, rest, "/api/v1/sessions?perPage=50").await?;
        if let Some(item) = listed(&list, session_id) {
            if item["status"] == status {
                log.record(format!("the daemon lists {session_id} as {status}: {item}"));
                return Ok(list);
            }
        }
        last = list;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "the daemon's session list never showed {session_id} as {status}; it showed {last}; {}",
        log.context()
    )
}

/// A file's lines, or none while it does not exist.
fn lines_of(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Read an SSE body into `seen` until it contains `needle`.
async fn read_sse_until(
    events: &mut (impl futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin),
    seen: &mut String,
    needle: &str,
    log: &TestLog,
) -> Result<()> {
    let deadline = Instant::now() + SEEN_TIMEOUT;
    while !seen.contains(needle) {
        ensure!(
            Instant::now() < deadline,
            "the event stream never sent {needle}: {seen:?}; {}",
            log.context()
        );
        match tokio::time::timeout(Duration::from_secs(5), events.next()).await {
            Ok(Some(chunk)) => seen.push_str(&String::from_utf8_lossy(&chunk?)),
            Ok(None) => bail!("the event stream ended: {seen:?}; {}", log.context()),
            Err(_) => {}
        }
    }
    Ok(())
}

// =============================================================================
// test_local_webui_lists_fleet_sessions
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_local_webui_lists_fleet_sessions() -> Result<()> {
    const PROMPT: &str = "Self-Hosted-Fleet M15 listing probe";
    let mut log = TestLog::create(SUITE, "test_local_webui_lists_fleet_sessions")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let release = root.join("release");
    let hub = Hub::new(root.join("hub-home"), "hub-m15l")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    // The session runs until the test releases it, so it is seen running.
    let executor = enroll(
        &hub,
        root,
        "m15-list",
        &format!(
            "while [ ! -e '{}' ]; do sleep 0.2; done; exit 0",
            release.display()
        ),
        None,
        &mut log,
    )
    .await?;

    let proxy = RecordingProxy::start(&hub.rest_base());
    let workstation = Workstation::start(root, &proxy.url(), &hub.api_key, &mut log).await?;
    let rest = workstation.rest_url()?;
    let http = reqwest::Client::builder().no_proxy().build()?;

    let before = daemon_json(&http, &rest, "/api/v1/sessions?perPage=50").await?;
    log.record(format!("the daemon's sessions before: {before}"));
    let total_before = before["total"].as_u64().unwrap_or(0);

    // Placed at the hub, not through the daemon.
    let session = place_at_hub(&hub, &executor.executor_id, PROMPT, &mut log).await?;
    assert_eq!(
        placed_executor(&hub.db_path, &session).await?.as_deref(),
        Some(executor.executor_id.as_str()),
        "the hub placed it on the executor; {}",
        log.context()
    );
    wait_for_status(&hub, &session, |status| status == "running", &mut log).await?;

    // --- the merged list: the session, with its origin ----------------------
    let list = wait_listed(&http, &rest, &session, "running", &mut log).await?;
    let item = listed(&list, &session).context("listed")?;
    assert_eq!(
        origin_of(item),
        (Some(SERVER_NAME), Some(executor.executor_id.as_str())),
        "the session is listed with its server and executor: {item}; {}",
        log.context()
    );
    // The hub's agent, serialized exactly as every listed session's agent is
    // (the enum's variant name, `Claude`; `AGENT` is its CLI name).
    let agent = serde_json::to_value(
        AGENT
            .parse::<ah_domain_types::AgentSoftware>()
            .map_err(|error| anyhow::anyhow!("{AGENT} names no agent: {error:?}"))?,
    )?;
    assert_eq!(
        item["agent"]["agent"]["software"], agent,
        "the session's agent is the hub's: {item}"
    );
    assert_eq!(
        list["total"].as_u64(),
        Some(total_before + 1),
        "the total counts the fleet session with the local ones: {list}"
    );
    let running = daemon_json(&http, &rest, "/api/v1/sessions?status=running").await?;
    ensure!(
        listed(&running, &session).is_some(),
        "a status filter keeps a matching fleet session: {running}; {}",
        log.context()
    );
    let completed = daemon_json(&http, &rest, "/api/v1/sessions?status=completed").await?;
    ensure!(
        listed(&completed, &session).is_none(),
        "a status filter drops a fleet session in another status: {completed}; {}",
        log.context()
    );
    let of_a_task = daemon_json(&http, &rest, "/api/v1/sessions?task_id=some-local-task").await?;
    ensure!(
        listed(&of_a_task, &session).is_none(),
        "a local task's sessions do not include the fleet's: {of_a_task}; {}",
        log.context()
    );

    // --- the session itself, as the hub reports it ---------------------------
    let shown = daemon_json(&http, &rest, &format!("/api/v1/sessions/{session}")).await?;
    log.record(format!(
        "GET /api/v1/sessions/{session} at the daemon: {shown}"
    ));
    assert_eq!(shown["id"], session.as_str(), "{shown}");
    assert_eq!(
        shown["task"]["prompt"], PROMPT,
        "the session is the hub's own view of it (the index has no prompt): {shown}"
    );
    assert_eq!(
        origin_of(&shown),
        (Some(SERVER_NAME), Some(executor.executor_id.as_str())),
        "{shown}"
    );
    let unknown = http.get(format!("{rest}/api/v1/sessions/no-such-session")).send().await?;
    assert_eq!(
        unknown.status().as_u16(),
        404,
        "an unknown session is still 404"
    );

    // --- live updates: the session's event stream follows the index ----------
    let mut events = http
        .get(format!("{rest}/api/v1/sessions/{session}/events"))
        .send()
        .await?
        .error_for_status()?
        .bytes_stream();
    let mut seen = String::new();
    read_sse_until(&mut events, &mut seen, "\"status\":\"running\"", &log).await?;
    log.record(format!("event stream, first: {seen:?}"));
    ensure!(
        seen.contains("event: session"),
        "status changes arrive as the local stream's session events: {seen:?}"
    );

    std::fs::write(&release, b"go")?;
    wait_for_status(&hub, &session, |status| status == "completed", &mut log).await?;
    read_sse_until(&mut events, &mut seen, "\"status\":\"completed\"", &log).await?;
    log.record(format!("event stream, after the release: {seen:?}"));
    drop(events);
    let list = wait_listed(&http, &rest, &session, "completed", &mut log).await?;
    let item = listed(&list, &session).context("listed")?;
    ensure!(
        item["ended_at"].is_string() || item["endedAt"].is_string(),
        "the listed session has ended, as the hub records it: {item}; {}",
        log.context()
    );

    // Server side: all of it came from the hub's lifecycle feed and one read
    // of the session over the pooled connection with the catalog's API key;
    // nothing was raised to its full stream, and nothing created at the hub.
    let pooled = proxy
        .connection_of(ah_rest_api_contract::SESSION_LIFECYCLE_EVENTS_PATH)
        .context("the daemon follows the hub's lifecycle feed")?;
    let reads = proxy.requests_to("GET", &format!("/api/v1/sessions/{session}"));
    log.record(format!("reads of the session at the hub: {reads:?}"));
    ensure!(
        !reads.is_empty()
            && reads.iter().all(|request| {
                request.connection == pooled && request.auth_scheme.as_deref() == Some("ApiKey")
            }),
        "the session view was read at the hub over the pooled connection: {reads:?}; {}",
        log.context()
    );
    let raised: Vec<_> = proxy
        .requests()
        .into_iter()
        .filter(|request| {
            request.path.ends_with(&format!("{session}/events"))
                || request.path.ends_with(&format!("{session}/pty"))
                || request.path.ends_with(&format!("{session}/terminal"))
        })
        .collect();
    ensure!(
        raised.is_empty(),
        "listing and following the session raises nothing at the hub: {raised:?}; {}",
        log.context()
    );
    ensure!(
        proxy.requests_to("POST", "/api/v1/tasks").is_empty(),
        "the daemon created nothing at the hub; {}",
        log.context()
    );
    let snapshot = workstation.remote_sessions().await.context("GetRemoteSessions")?;
    ensure!(
        snapshot.elevations.is_empty(),
        "nothing is elevated: {:?}; {}",
        snapshot.elevations,
        log.context()
    );

    workstation.stop().await;
    proxy.cut().await;
    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}

// =============================================================================
// test_local_webui_terminal_attaches_fleet_session
// =============================================================================

/// The terminal WebSocket the WebUI panel opens, read on a thread-free task:
/// everything its `pty` frames painted, decoded.
struct Panel {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    painted: String,
}

impl Panel {
    async fn open(rest: &str, session: &str, query: &str) -> Result<Self> {
        let url = format!(
            "{}/api/v1/sessions/{session}/terminal{query}",
            rest.replacen("http", "ws", 1)
        );
        let (socket, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .with_context(|| format!("open the terminal WebSocket {url}"))?;
        Ok(Self {
            socket,
            painted: String::new(),
        })
    }

    /// Read frames until the painted text contains `needle` or `wait` passes;
    /// whether it did.
    async fn wait_for(&mut self, needle: &str, wait: Duration) -> Result<bool> {
        let deadline = Instant::now() + wait;
        while !self.painted.contains(needle) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            match tokio::time::timeout(left, self.socket.next()).await {
                Ok(Some(Ok(WsMessage::Text(text)))) => {
                    let frame: serde_json::Value = serde_json::from_str(&text)?;
                    if frame["type"] == "pty" {
                        let data = frame["data"].as_str().unwrap_or_default();
                        let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
                        self.painted.push_str(&String::from_utf8_lossy(&bytes));
                    }
                }
                Ok(Some(Ok(WsMessage::Close(_)))) | Ok(None) => return Ok(false),
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(error))) => bail!("the terminal WebSocket failed: {error}"),
                Err(_) => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Type `line` and Enter, as the panel sends keystrokes.
    async fn type_line(&mut self, line: &str) -> Result<()> {
        let data = base64::engine::general_purpose::STANDARD.encode(format!("{line}\r"));
        self.socket
            .send(WsMessage::Text(
                serde_json::json!({"type": "input", "encoding": "base64", "data": data})
                    .to_string(),
            ))
            .await
            .context("type into the terminal")
    }

    async fn close(mut self) {
        let _ = self.socket.close(None).await;
    }
}

/// Wait until the daemon reports `session` elevated with `subscribers` local
/// subscribers (0: not elevated).
async fn wait_elevation(
    workstation: &Workstation,
    session: &str,
    subscribers: usize,
    log: &TestLog,
) -> Result<()> {
    let deadline = Instant::now() + SEEN_TIMEOUT;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        if let Some(snapshot) = workstation.remote_sessions().await {
            let count = snapshot
                .elevations
                .iter()
                .find(|row| row.session_id == session && row.server == SERVER_NAME)
                .map_or(0, |row| row.subscribers);
            if count == subscribers {
                return Ok(());
            }
            last = snapshot.elevations;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!(
        "the daemon never reported {session} with {subscribers} elevated subscribers: {last:?}; {}",
        log.context()
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_local_webui_terminal_attaches_fleet_session() -> Result<()> {
    const MARKER: &str = "M15-TERMINAL-IS-UP";
    const TYPED: &str = "m15-keys-through-the-daemon";
    const WATCHED: &str = "m15-keys-from-a-read-only-panel";

    let mut log = TestLog::create(SUITE, "test_local_webui_terminal_attaches_fleet_session")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    // What reached the session's terminal, as the session itself records it.
    let received = root.join("received.lines");
    let hub = Hub::new(root.join("hub-home"), "hub-m15t")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    let executor = enroll(
        &hub,
        root,
        "m15-term",
        &format!(
            "exec </dev/tty; echo {MARKER}; while read line; do echo \"$line\" >> '{}'; \
             echo \"pty-answered:$line\"; done",
            received.display()
        ),
        None,
        &mut log,
    )
    .await?;
    let proxy = RecordingProxy::start(&hub.rest_base());
    let workstation = Workstation::start(root, &proxy.url(), &hub.api_key, &mut log).await?;
    let rest = workstation.rest_url()?;
    let http = reqwest::Client::builder().no_proxy().build()?;

    let session = place_at_hub(
        &hub,
        &executor.executor_id,
        "Self-Hosted-Fleet M15 terminal probe",
        &mut log,
    )
    .await?;
    wait_for_status(&hub, &session, |status| status == "running", &mut log).await?;
    let socket = executor.socket_dir.join(format!("{session}.sock"));
    let deadline = Instant::now() + RUN_TIMEOUT;
    while !socket.exists() {
        ensure!(
            Instant::now() < deadline,
            "the executor never bound {}; {}",
            socket.display(),
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    wait_listed(&http, &rest, &session, "running", &mut log).await?;
    wait_elevation(&workstation, &session, 0, &log).await?;

    // --- interactive: the panel drives the session's PTY ---------------------
    let mut panel = Panel::open(&rest, &session, "").await?;
    let painted = panel.wait_for(MARKER, SEEN_TIMEOUT).await?;
    log.record(format!(
        "interactive panel painted={painted}: {:?}",
        panel.painted
    ));
    ensure!(
        painted,
        "the panel must repaint the session's terminal; {}",
        log.context()
    );
    wait_elevation(&workstation, &session, 1, &log).await?;
    log.record("the session is elevated while the panel is open");
    panel.type_line(TYPED).await?;
    let answered = panel.wait_for(&format!("pty-answered:{TYPED}"), SEEN_TIMEOUT).await?;
    log.record(format!(
        "typed line answered={answered}: {:?}",
        panel.painted
    ));
    ensure!(
        answered,
        "a line typed into the panel must reach the session and be answered; {}",
        log.context()
    );
    ensure!(
        lines_of(&received) == [TYPED],
        "the session read exactly the typed line: {:?}; {}",
        lines_of(&received),
        log.context()
    );
    panel.close().await;
    wait_elevation(&workstation, &session, 0, &log).await?;
    log.record("closing the panel lowered the session back to lifecycle tracking");

    // --- read-only: the panel shows the session, and nothing it types lands --
    let mut watcher = Panel::open(&rest, &session, "?mode=observer").await?;
    let painted = watcher.wait_for(&format!("pty-answered:{TYPED}"), SEEN_TIMEOUT).await?;
    log.record(format!(
        "read-only panel painted={painted}: {:?}",
        watcher.painted
    ));
    ensure!(
        painted,
        "a read-only panel repaints the session's screen; {}",
        log.context()
    );
    wait_elevation(&workstation, &session, 1, &log).await?;
    watcher.type_line(WATCHED).await?;
    let leaked = watcher
        .wait_for(&format!("pty-answered:{WATCHED}"), Duration::from_secs(8))
        .await?;
    ensure!(
        !leaked && lines_of(&received) == [TYPED],
        "a read-only panel's keys never reach the session: answered={leaked}, read {:?}; {}",
        lines_of(&received),
        log.context()
    );
    // An abnormal close: the watcher's connection goes away with no close
    // frame (a browser tab killed). The daemon must still release the
    // elevation lease the panel held.
    drop(watcher);
    wait_elevation(&workstation, &session, 0, &log).await?;
    log.record("dropping the read-only panel without a close frame lowered the session too");

    // An unknown session is refused before any upgrade.
    let refused = http
        .get(format!("{rest}/api/v1/sessions/no-such-session/terminal"))
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await?;
    assert_eq!(
        refused.status().as_u16(),
        404,
        "an unknown session's terminal is 404"
    );

    // Server side: each panel opened one terminal WebSocket at the hub, with
    // the catalog entry's API key, on a connection of its own (an upgrade
    // cannot ride the pooled HTTP/2 connection); the elevation's streams rode
    // the pooled one.
    let upgrades = proxy.requests_to("GET", &format!("/api/v1/sessions/{session}/terminal"));
    log.record(format!("terminal upgrades at the hub: {upgrades:?}"));
    let pooled = proxy
        .connection_of(ah_rest_api_contract::SESSION_LIFECYCLE_EVENTS_PATH)
        .context("the daemon follows the hub's lifecycle feed")?;
    ensure!(
        upgrades.len() == 2
            && upgrades.iter().all(|request| {
                request.auth_scheme.as_deref() == Some("ApiKey") && request.connection != pooled
            }),
        "two terminal upgrades reached the hub with the ApiKey scheme: {upgrades:?}; {}",
        log.context()
    );
    let elevated = proxy.requests_to("GET", &format!("/api/v1/sessions/{session}/events"));
    ensure!(
        !elevated.is_empty() && elevated.iter().all(|request| request.connection == pooled),
        "the open panels raised the session's event stream over the pooled connection: \
         {elevated:?}; {}",
        log.context()
    );

    workstation.stop().await;
    proxy.cut().await;
    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}
