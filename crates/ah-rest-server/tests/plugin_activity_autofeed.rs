// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **X9a** verification (closes the X8 commercial-activity
//! residual): a DEPLOYED `ah-rest-server` auto-serves LIVE commercial `activity`
//! cards from a supervised host that loads a REAL commercial `work-activity`
//! plugin fixture — the leg X8a/X8b/X8c could not exercise because no commercial
//! fixture existed.
//!
//! This drives the REAL production glue end-to-end, reusing the X8a
//! [`PluginHostSupervisor`] + the X7b/X8 activity relay + the host `serve.ts`
//! path:
//!
//!   1. the supervisor spawns + supervises the REAL `tsx serve.ts` host pointed at
//!      the `plugins-live-activity` fixture set (a commercial `work-activity`
//!      plugin that `pushActivity`s two informational items);
//!   2. with the commercial capability ON, the host loads the plugin, runs it in a
//!      real `worker_thread`, and streams each `activity/item` up its stdout;
//!   3. the supervisor feeds those through the frozen `build_activity_feed`
//!      (host-ordered + host-sanitized) into the shared `PluginFrameHub`, and the
//!      `GET /api/v1/plugin/activity` SSE route serves the card snapshot — with NO
//!      test pushing the item.
//!
//! On OSS (commercial OFF) the route is `404` (the payload is never fetched) AND
//! the host tier-gates the commercial plugin out before spawning any worker, so
//! nothing is ever emitted.

mod plugin_host_support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

/// The commercial `work-activity` fixture directory.
fn activity_plugins_dir() -> PathBuf {
    repo_root().join("js-libs/plugin-host/tests/fixtures/plugins-live-activity")
}

/// A supervisor config pointed at the commercial activity fixture + the real host.
fn host_config(commercial: bool) -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: activity_plugins_dir(),
        tsx_bin: plugin_host_support::repo_tsx_bin(),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    }
}

/// Point the server-side supervisor env at the fixture/host (mirrors what a
/// deployed launcher sets), matching `PluginHostConfig::from_env`.
fn set_host_env() {
    let root = repo_root();
    std::env::set_var("AH_PLUGIN_HOST_PLUGINS_DIR", activity_plugins_dir());
    std::env::set_var(
        "AH_PLUGIN_HOST_TSX_BIN",
        plugin_host_support::repo_tsx_bin(),
    );
    std::env::set_var(
        "AH_PLUGIN_HOST_SERVE_ENTRY",
        root.join("js-libs/plugin-host/src/serve.ts"),
    );
}

async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", routes());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Open an SSE connection to `path`, returning the stream once `200` headers land.
async fn open_sse(addr: std::net::SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200 for {path}, got: {}",
        headers.chars().take(200).collect::<String>()
    );
    stream
}

async fn read_until(stream: &mut TcpStream, needle: &str, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                acc.extend_from_slice(&buf[..n]);
                if String::from_utf8_lossy(&acc).contains(needle) {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}

/// Read until `acc` contains every needle in `needles` or the deadline elapses.
async fn read_until_all(
    stream: &mut TcpStream,
    acc: &mut String,
    needles: &[&str],
    timeout: Duration,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    loop {
        if needles.iter().all(|n| acc.contains(n)) {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
            Ok(Err(_)) | Err(_) => break,
        }
    }
}

async fn wait_for_pid(sup: &PluginHostSupervisor, timeout: Duration) -> u32 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = sup.child_pid() {
            return pid;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("supervisor never reported a child pid");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// X9a — commercial ON: the deployed server auto-serves LIVE activity cards from a
/// REAL supervised host loading the commercial `work-activity` fixture, host-
/// ordered + host-sanitized, with NO test push.
#[tokio::test]
async fn test_commercial_activity_autofeeds_from_supervised_host() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    std::env::set_var("AH_PLUGIN_COMMERCIAL", "1");
    set_host_env();

    let addr = spawn_routes().await;

    // Subscribe to the commercial activity SSE route BEFORE the host emits so the
    // broadcast reaches us (the hub does not replay to late subscribers).
    let mut activity = open_sse(addr, "/api/v1/plugin/activity").await;

    // The server spawns + supervises the host subprocess (commercial tier). This is
    // the SAME entry the deployed server uses; the test pushes NOTHING into the hub.
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config(true))
        .expect("host is spawned when experimental.plugins is on");
    let _pid = wait_for_pid(&sup, Duration::from_secs(20)).await;

    // LIVE activity cards: the commercial work-activity plugin's two items, streamed
    // up as `activity/item`, relayed through the frozen host-ordered/sanitized feed.
    let mut acc = String::new();
    read_until_all(
        &mut activity,
        &mut acc,
        &["review.performed", "issue.created"],
        Duration::from_secs(30),
    )
    .await;

    assert!(
        acc.contains("event: plugin.activity.state"),
        "expected an activity-state event, got: {acc}"
    );
    assert!(
        acc.contains("Performed a code review"),
        "expected the review activity item title, got: {acc}"
    );
    assert!(
        acc.contains("Opened issue #17"),
        "expected the issue activity item title, got: {acc}"
    );
    // Host-sanitized: no raw ANSI/control bytes survive into the served card.
    assert!(
        !acc.contains('\u{1b}'),
        "activity card text must be host-sanitized (no ANSI escapes)"
    );

    // Host-owned ordering: the plugin pushed the items in REVERSE sortKey order
    // (issue sortKey=2 first, review sortKey=1 second); the frozen feed re-orders by
    // sortKey, so in the LATEST snapshot the review (sortKey=1) leads the issue.
    let last_event = acc
        .rsplit("event: plugin.activity.state")
        .next()
        .expect("at least one activity-state event");
    let review_idx = last_event.find("review.performed");
    let issue_idx = last_event.find("issue.created");
    assert!(
        matches!((review_idx, issue_idx), (Some(r), Some(i)) if r < i),
        "host-ordered feed must lead with the sortKey=1 review item; got review={review_idx:?} issue={issue_idx:?} in:\n{last_event}"
    );

    sup.shutdown().await;
}

/// X9a — OSS (commercial OFF): the activity route is `404` (the payload is never
/// fetched) and the supervised host tier-gates the commercial plugin out before
/// spawning any worker, so no activity item is ever emitted.
#[tokio::test]
async fn test_oss_activity_route_404_and_host_drops_commercial_plugin() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    std::env::remove_var("AH_PLUGIN_COMMERCIAL");
    set_host_env();

    let addr = spawn_routes().await;

    // The commercial activity route 404s on OSS — the payload is never fetched.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = "GET /api/v1/plugin/activity HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n";
    stream.write_all(req.as_bytes()).await.unwrap();
    let resp = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        resp.contains("HTTP/1.1 404"),
        "expected 404 on OSS, got: {}",
        resp.chars().take(200).collect::<String>()
    );

    // The supervised host (commercial OFF) still runs, but on the inbox/frames
    // channels the commercial plugin contributes nothing: it is tier-gated out
    // before any worker is spawned. Subscribe to the (open) frames route and prove
    // no work-activity content ever appears.
    let mut frames = open_sse(addr, "/api/v1/plugin/frames").await;
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config(false))
        .expect("host is spawned when experimental.plugins is on");
    let _pid = wait_for_pid(&sup, Duration::from_secs(20)).await;

    // Give the host ample time to start + (not) emit; assert nothing from the
    // dropped commercial plugin ever reaches the feed.
    let body = read_until(&mut frames, "work-activity", Duration::from_secs(8)).await;
    assert!(
        !body.contains("work-activity"),
        "the commercial plugin must be tier-gated out on OSS (nothing emitted), got: {body}"
    );

    sup.shutdown().await;
}
