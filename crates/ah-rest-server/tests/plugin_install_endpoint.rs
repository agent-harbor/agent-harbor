// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **X8d** verification: the flag-gated production install
//! endpoint activates a plugin in the DEPLOYED, running server — end to end
//! THROUGH the HTTP layer.
//!
//! X8c built + proved [`install_extra`]/[`disable_extra`] as the server-owned
//! activation primitive, but nothing on the real server invoked it. X8d mounts
//! `POST /api/v1/plugin/extras/{install,disable}` and wires them to that flow.
//! This test drives the WHOLE thing over real HTTP/TCP: it starts the REAL
//! supervised `tsx serve.ts` host + mounts the REAL production routes, opens the
//! frames + inbox SSE, asserts the target `x8c-live` plugin's marker is ABSENT,
//! then POSTs to the real install endpoint (over TCP, NOT calling the Rust fn
//! directly). It asserts the response is success AND the marker now appears LIVE
//! on the already-open SSE (the running host activated it) AND its agent skills
//! landed on disk; then POSTs the disable endpoint and asserts the marker stops +
//! skills removed. With the flag OFF the endpoint 404s and nothing activates.

mod plugin_host_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::plugin_frames::routes as frame_routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_rest_server::plugin_install::{register_host_supervisor, routes as install_routes};
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A unique token the purpose-built `x8c-live` plugin emits in its panel + inbox,
/// and which nothing in the base X5 set ever emits.
const MARKER: &str = "X8C_LIVE_MARKER";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn extra_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extra-x8c-live")
}

/// Recursively copy a directory tree.
fn copy_tree(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

/// A supervisor config pointed at a WRITABLE temp copy of the base plugin set so
/// the endpoint can add/remove plugins under it and reload the running host.
fn host_config(plugins_dir: &Path) -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: plugins_dir.to_path_buf(),
        tsx_bin: plugin_host_support::repo_tsx_bin(),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    }
}

/// Mount the REAL production plugin routes — the frame/inbox SSE (X7a/X8a) AND the
/// X8d install/disable endpoints — exactly as `server.rs` merges them.
async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", frame_routes().merge(install_routes()));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Open an SSE connection to `path`, returning the stream once the `200` headers
/// arrive (so the route handler has subscribed to the hub).
async fn open_sse(addr: std::net::SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let headers = read_until_count(
        &mut stream,
        &mut String::new(),
        "\r\n\r\n",
        1,
        Duration::from_secs(5),
    )
    .await;
    assert!(headers >= 1, "expected SSE 200 headers for {path}");
    stream
}

/// POST `body` (JSON) to `path` over a fresh TCP connection and return the raw
/// HTTP response (status line + headers + body). Real HTTP, not a Rust call.
async fn post_json(addr: std::net::SocketAddr, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => acc.extend_from_slice(&buf[..n]),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}

/// Read into `acc` until it contains at least `min` occurrences of `needle` or the
/// deadline elapses; returns the final occurrence count.
async fn read_until_count(
    stream: &mut TcpStream,
    acc: &mut String,
    needle: &str,
    min: usize,
    timeout: Duration,
) -> usize {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    loop {
        if acc.matches(needle).count() >= min {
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
    acc.matches(needle).count()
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

/// X8d — a real HTTP POST to the install endpoint activates the plugin LIVE in the
/// running host (marker on the already-open SSE + skills on disk); disable reverses.
#[tokio::test]
async fn test_install_endpoint_activates_plugin() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");

    // A WRITABLE temp copy of the base X5 set (WITHOUT the target x8c-live plugin).
    let tmp = tempfile::tempdir().unwrap();
    let plugins_dir = tmp.path().join("plugins");
    copy_tree(
        &repo_root().join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
        &plugins_dir,
    );
    assert!(
        !plugins_dir.join("x8c-live").exists(),
        "the base set must NOT already contain the target plugin"
    );

    // Point the server-side host resolution at the temp copy + real host — the same
    // env the deployed server's `PluginHostConfig::from_env` + the install endpoint
    // read.
    std::env::set_var("AH_PLUGIN_HOST_PLUGINS_DIR", &plugins_dir);
    std::env::set_var(
        "AH_PLUGIN_HOST_TSX_BIN",
        plugin_host_support::repo_tsx_bin(),
    );
    std::env::set_var(
        "AH_PLUGIN_HOST_SERVE_ENTRY",
        repo_root().join("js-libs/plugin-host/src/serve.ts"),
    );

    let addr = spawn_routes().await;
    // Long-lived subscriptions opened BEFORE the host emits so the broadcast reaches
    // them (the hub does not replay to late subscribers).
    let mut frames = open_sse(addr, "/api/v1/plugin/frames").await;
    let mut inbox = open_sse(addr, "/api/v1/plugin/inbox").await;

    // The server spawns + supervises the host; X8d registers it so the endpoint can
    // reach THIS running host. (In `server.rs` this pair runs at startup.)
    let sup = Arc::new(
        PluginHostSupervisor::spawn_if_enabled(host_config(&plugins_dir))
            .expect("host is spawned when experimental.plugins is on"),
    );
    register_host_supervisor(&sup);
    wait_for_pid(&sup, Duration::from_secs(20)).await;

    // ---- BEFORE install: base feed is live, target marker is ABSENT -------------
    let mut frame_acc = String::new();
    let base_before = read_until_count(
        &mut frames,
        &mut frame_acc,
        "Repository Stats",
        1,
        Duration::from_secs(30),
    )
    .await;
    assert!(
        base_before >= 1,
        "base plugin feed must be live before install"
    );
    assert_eq!(
        frame_acc.matches(MARKER).count(),
        0,
        "the target plugin's marker must be ABSENT from the live feed before install"
    );

    // ---- INSTALL via a REAL HTTP POST to the production endpoint -----------------
    let agents_root = tmp.path().join("agent-home");
    let install_body = serde_json::json!({
        "extraDir": extra_dir(),
        "agentsRoot": agents_root,
    })
    .to_string();
    let install_resp = post_json(addr, "/api/v1/plugin/extras/install", &install_body).await;
    assert!(
        install_resp.contains("HTTP/1.1 200"),
        "install endpoint must return 200, got: {}",
        install_resp.chars().take(200).collect::<String>()
    );
    assert!(
        install_resp.contains("\"activated\":true"),
        "install response must report the plugin activated, got: {install_resp}"
    );
    assert!(
        install_resp.contains("x8c-live"),
        "install response must name the activated extra, got: {install_resp}"
    );

    // (a) The bundled agent skills GENUINELY landed as real on-disk files (X7d).
    for rel in [
        ".claude/skills/x8c-live/SKILL.md",
        ".codex/skills/x8c-live/SKILL.md",
        ".cursor/skills/x8c-live/SKILL.md",
    ] {
        let path = agents_root.join(rel);
        assert!(path.is_file(), "install must land the agent skill at {rel}");
        assert!(
            std::fs::read_to_string(&path).unwrap().contains("X8C Live Skill"),
            "landed skill must carry the bundled payload ({rel})"
        );
    }
    assert!(
        plugins_dir.join("x8c-live/ah-plugin.json").is_file(),
        "install must stage the plugin package into the host plugins dir"
    );

    // (b) The plugin is now LIVE: its unique marker appears on the SAME frames SSE
    // that was open BEFORE the POST — the running host reloaded + re-discovered it,
    // driven THROUGH the HTTP endpoint (not injected by the test).
    let marker_frames = read_until_count(
        &mut frames,
        &mut frame_acc,
        MARKER,
        1,
        Duration::from_secs(30),
    )
    .await;
    assert!(
        marker_frames >= 1,
        "the installed plugin's panel must appear LIVE on the frames feed after the HTTP install"
    );

    // Its inbox item likewise appears LIVE on the inbox SSE.
    let mut inbox_acc = String::new();
    let marker_inbox = read_until_count(
        &mut inbox,
        &mut inbox_acc,
        MARKER,
        1,
        Duration::from_secs(30),
    )
    .await;
    assert!(
        marker_inbox >= 1,
        "the installed plugin's inbox item must appear LIVE on the inbox feed"
    );

    // Snapshot the marker + base counts at the moment of disable.
    let marker_count_at_disable = frame_acc.matches(MARKER).count();
    let base_count_at_disable = frame_acc.matches("Repository Stats").count();

    // ---- DISABLE via a REAL HTTP POST -------------------------------------------
    let disable_body = serde_json::json!({ "extra": "x8c-live" }).to_string();
    let disable_resp = post_json(addr, "/api/v1/plugin/extras/disable", &disable_body).await;
    assert!(
        disable_resp.contains("HTTP/1.1 200"),
        "disable endpoint must return 200, got: {}",
        disable_resp.chars().take(200).collect::<String>()
    );
    assert!(
        disable_resp.contains("\"disabled\":true"),
        "disable response must report the extra disabled, got: {disable_resp}"
    );

    // The landed skills are removed (X7d reconciliation).
    for rel in [
        ".claude/skills/x8c-live/SKILL.md",
        ".codex/skills/x8c-live/SKILL.md",
        ".cursor/skills/x8c-live/SKILL.md",
    ] {
        assert!(
            !agents_root.join(rel).exists(),
            "disable must remove the landed skill at {rel}"
        );
    }
    assert!(
        !plugins_dir.join("x8c-live").exists(),
        "disable must drop the plugin package from the host plugins dir"
    );

    // Frames STOP: the reloaded host re-emits the base feed (a FRESH "Repository
    // Stats" frame arrives, proving it is up + streaming) but NO new target marker.
    let base_after = read_until_count(
        &mut frames,
        &mut frame_acc,
        "Repository Stats",
        base_count_at_disable + 1,
        Duration::from_secs(30),
    )
    .await;
    assert!(
        base_after > base_count_at_disable,
        "the reloaded host must resume streaming the base feed after disable"
    );
    assert_eq!(
        frame_acc.matches(MARKER).count(),
        marker_count_at_disable,
        "the disabled plugin must emit NO further frames (marker count frozen)"
    );

    sup.shutdown().await;
}

/// X8d — flag OFF: the install / disable endpoints 404 and nothing activates.
#[tokio::test]
async fn test_install_endpoint_404s_when_flag_off() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "0");

    // A temp plugins dir the endpoint would stage into if it (wrongly) ran.
    let tmp = tempfile::tempdir().unwrap();
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::env::set_var("AH_PLUGIN_HOST_PLUGINS_DIR", &plugins_dir);
    let agents_root = tmp.path().join("agent-home");

    let addr = spawn_routes().await;

    let install_body = serde_json::json!({
        "extraDir": extra_dir(),
        "agentsRoot": agents_root,
    })
    .to_string();
    let install_resp = post_json(addr, "/api/v1/plugin/extras/install", &install_body).await;
    assert!(
        install_resp.contains("HTTP/1.1 404"),
        "install endpoint must 404 when the flag is off, got: {}",
        install_resp.chars().take(200).collect::<String>()
    );

    let disable_body = serde_json::json!({ "extra": "x8c-live" }).to_string();
    let disable_resp = post_json(addr, "/api/v1/plugin/extras/disable", &disable_body).await;
    assert!(
        disable_resp.contains("HTTP/1.1 404"),
        "disable endpoint must 404 when the flag is off, got: {}",
        disable_resp.chars().take(200).collect::<String>()
    );

    // Nothing was staged and no skills landed.
    assert!(
        !plugins_dir.join("x8c-live").exists(),
        "flag-off install must stage no plugin package"
    );
    assert!(
        !agents_root.exists(),
        "flag-off install must land no agent skills"
    );
}
