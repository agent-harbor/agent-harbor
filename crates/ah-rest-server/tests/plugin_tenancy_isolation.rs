// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **X9b-2** verification: the DEPLOYED tenant-aware path proves
//! per-tenant enablement isolation on the LIVE SSE feed, and the hybrid
//! shared/tenant execution tiers on the live host.
//!
//! These drive the REAL production glue end to end: the REAL supervised
//! `tsx js-libs/plugin-host/src/serve.ts` host (which runs each plugin in real
//! `worker_threads`), the REAL `PluginFrameHub` per-tenant channels, the REAL
//! tenant-scoped `GET /api/v1/plugin/{frames,inbox}` SSE routes, and the REAL
//! `POST /api/v1/plugin/{enable,disable}` enablement endpoints — all over a live
//! `axum::serve`. Nothing is test-injected into the hub; every frame arrives from
//! the running host, tenant-tagged, routed to the subscribing tenant's channel.
//!
//! - `test_deployed_per_tenant_enablement_isolation` (the Q1 test): a plugin
//!   enabled for tenant A streams LIVE on A's feed and is ABSENT on B's; enabling
//!   for B makes it appear on B; disabling for A stops it on A while it continues
//!   on B. Tenant B NEVER receives tenant A's tenant-tier frames.
//! - `test_deployed_shared_tier_broadcasts_tenant_tier_isolated`: a `scope:"shared"`
//!   contribution runs in ONE shared execution whose single frame reaches BOTH
//!   enabled tenants (identical execution nonce on both feeds proves one run),
//!   while a `scope:"tenant"` contribution is per-tenant (A's frame never on B's).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::plugin_frames::routes as frame_routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_rest_server::plugin_install::register_host_supervisor;
use ah_rest_server::plugin_tenancy;
use ah_rest_server::plugin_tenancy::routes as tenancy_routes;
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

fn tenancy_plugins_dir() -> PathBuf {
    repo_root().join("js-libs/plugin-host/tests/fixtures/plugins-tenancy")
}

/// A unique temp path for THIS test process's enablement file (nextest runs each
/// test in its own process, so there is no collision).
fn enablement_file() -> PathBuf {
    std::env::temp_dir().join(format!("ah-x9b2-enablement-{}.json", std::process::id()))
}

/// Point BOTH the supervisor (spawned directly) and the enablement control plane at
/// the real fixtures/host + this process's enablement file, mirroring the env knobs
/// `PluginHostConfig::from_env` + `plugin_tenancy` read.
fn set_host_env() {
    let root = repo_root();
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    std::env::set_var("AH_PLUGIN_HOST_PLUGINS_DIR", tenancy_plugins_dir());
    std::env::set_var("AH_PLUGIN_HOST_TSX_BIN", root.join("node_modules/.bin/tsx"));
    std::env::set_var(
        "AH_PLUGIN_HOST_SERVE_ENTRY",
        root.join("js-libs/plugin-host/src/serve.ts"),
    );
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", enablement_file());
}

fn host_config() -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: tenancy_plugins_dir(),
        tsx_bin: root.join("node_modules/.bin/tsx"),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    }
}

/// Mount the REAL production routes: the per-tenant frame/inbox SSE (X7a/X8a/X9b-2)
/// AND the X9b-2 enable/disable endpoints, exactly as `server.rs` merges them.
async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", frame_routes().merge(tenancy_routes()));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Open a tenant-scoped SSE connection (`X-AH-Tenant: <tenant>`), returning the
/// stream once the `200` headers arrive (so the handler has subscribed to the
/// tenant's channel BEFORE any frame is produced).
async fn open_sse(addr: std::net::SocketAddr, path: &str, tenant: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\nX-AH-Tenant: {tenant}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200 for {path} (tenant {tenant}), got: {}",
        headers.chars().take(200).collect::<String>()
    );
    stream
}

/// POST `body` (JSON) to `path` over a fresh TCP connection and return the raw
/// response. Real HTTP, not a Rust call — the enable/disable endpoint reloads the
/// host and only responds once the fresh child is up.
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

/// Read from the socket until `needle` appears or the deadline elapses; returns all
/// bytes read so far.
async fn read_until(stream: &mut TcpStream, needle: &str, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if String::from_utf8_lossy(&acc).contains(needle) {
            break;
        }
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

/// Read from the socket for the WHOLE `window`, returning how many times `needle`
/// appeared. Used to (a) confirm a live tenant keeps ticking and (b) prove a
/// disabled tenant has gone quiet.
async fn count_in_window(stream: &mut TcpStream, needle: &str, window: Duration) -> usize {
    let deadline = tokio::time::Instant::now() + window;
    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    loop {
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

/// Extract the substring between `start` and the next `end` after it.
fn extract_between(hay: &str, start: &str, end: &str) -> Option<String> {
    let i = hay.find(start)? + start.len();
    let rest = &hay[i..];
    let j = rest.find(end)?;
    Some(rest[..j].to_string())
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

/// X9b-2 (Q1) — per-tenant enablement isolation on the LIVE deployed SSE feed.
#[tokio::test]
async fn test_deployed_per_tenant_enablement_isolation() {
    set_host_env();
    // Start from a clean enablement (empty file); the host comes up idle.
    plugin_tenancy::reset().expect("write initial empty enablement file");

    let addr = spawn_routes().await;

    // Subscribe A and B to BOTH frames + inbox BEFORE the plugin is enabled, so the
    // per-tenant broadcast (no replay to late joiners) reaches their channels.
    let mut a_frames = open_sse(addr, "/api/v1/plugin/frames", "tenant-a").await;
    let mut b_frames = open_sse(addr, "/api/v1/plugin/frames", "tenant-b").await;
    let mut a_inbox = open_sse(addr, "/api/v1/plugin/inbox", "tenant-a").await;
    let mut b_inbox = open_sse(addr, "/api/v1/plugin/inbox", "tenant-b").await;

    // Spawn + supervise the REAL host (idle: nothing enabled yet) and register it so
    // the enable/disable endpoints can reload it.
    let sup = Arc::new(
        PluginHostSupervisor::spawn_if_enabled(host_config())
            .expect("host spawned when experimental.plugins is on"),
    );
    register_host_supervisor(&sup);
    wait_for_pid(&sup, Duration::from_secs(20)).await;

    // ENABLE the plugin for tenant A ONLY, over the real HTTP endpoint. The endpoint
    // rewrites the enablement file + reloads the host, responding once it is back up.
    let resp = post_json(
        addr,
        "/api/v1/plugin/enable",
        r#"{"tenant":"tenant-a","plugin":"tenant-beacon"}"#,
    )
    .await;
    assert!(resp.contains("HTTP/1.1 200"), "enable(A) failed: {resp}");

    // A's feed shows the plugin LIVE — content produced by the running host, tagged
    // for tenant A, on A's channel.
    let a_body = read_until(&mut a_frames, "tenant: tenant-a", Duration::from_secs(30)).await;
    assert!(
        a_body.contains("event: plugin.panel.web.frame") && a_body.contains("Tenant Beacon"),
        "tenant A must see the live plugin panel, got: {}",
        a_body
            .chars()
            .rev()
            .take(400)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    );
    let a_inbox_body =
        read_until(&mut a_inbox, "Beacon for tenant-a", Duration::from_secs(30)).await;
    assert!(
        a_inbox_body.contains("event: plugin.inbox.state"),
        "tenant A must see the live plugin inbox item"
    );

    // B's feed is SILENT: the plugin is not enabled for B, so the host never runs it
    // for B and B's channel never carries a beacon frame or inbox item.
    let b_frame_hits =
        count_in_window(&mut b_frames, "Tenant Beacon", Duration::from_secs(3)).await;
    assert_eq!(
        b_frame_hits, 0,
        "tenant B must NOT see tenant A's plugin frames"
    );
    let b_inbox_hits = count_in_window(&mut b_inbox, "Beacon for", Duration::from_secs(2)).await;
    assert_eq!(
        b_inbox_hits, 0,
        "tenant B must NOT see tenant A's inbox item"
    );

    // ENABLE for tenant B too — now it appears on B's feed as well.
    let resp = post_json(
        addr,
        "/api/v1/plugin/enable",
        r#"{"tenant":"tenant-b","plugin":"tenant-beacon"}"#,
    )
    .await;
    assert!(resp.contains("HTTP/1.1 200"), "enable(B) failed: {resp}");
    let b_body = read_until(&mut b_frames, "tenant: tenant-b", Duration::from_secs(30)).await;
    assert!(
        b_body.contains("Tenant Beacon"),
        "tenant B must now see the plugin after being enabled"
    );
    // And B NEVER saw tenant A's tenant-tagged content on its channel.
    assert!(
        !b_body.contains("tenant: tenant-a"),
        "tenant B must NEVER receive tenant A's tenant-tier frames"
    );

    // DISABLE for tenant A — its frames stop for A while continuing for B.
    let resp = post_json(
        addr,
        "/api/v1/plugin/disable",
        r#"{"tenant":"tenant-a","plugin":"tenant-beacon"}"#,
    )
    .await;
    assert!(resp.contains("HTTP/1.1 200"), "disable(A) failed: {resp}");

    // Flush any pre-reload residual on A, then measure a fresh window: A is quiet.
    let _ = count_in_window(&mut a_frames, "Tenant Beacon", Duration::from_millis(800)).await;
    let a_after = count_in_window(&mut a_frames, "Tenant Beacon", Duration::from_secs(2)).await;
    assert_eq!(
        a_after, 0,
        "tenant A's frames must STOP after disable, saw {a_after}"
    );
    // B is still live: its heartbeat keeps arriving.
    let b_after = count_in_window(&mut b_frames, "Tenant Beacon", Duration::from_secs(2)).await;
    assert!(
        b_after >= 3,
        "tenant B must keep streaming after A is disabled, saw {b_after}"
    );

    sup.shutdown().await;
    let _ = std::fs::remove_file(enablement_file());
}

/// X9b-2 — the shared tier broadcasts one execution's frame to BOTH enabled tenants
/// while the tenant tier stays per-tenant, on the LIVE deployed path.
#[tokio::test]
async fn test_deployed_shared_tier_broadcasts_tenant_tier_isolated() {
    set_host_env();
    plugin_tenancy::reset().expect("write initial empty enablement file");
    // Pre-enable the hybrid plugin for BOTH tenants before the host comes up.
    plugin_tenancy::enable("tenant-a", "hybrid-beacon");
    plugin_tenancy::enable("tenant-b", "hybrid-beacon");
    plugin_tenancy::sync_to_host_file().expect("write enablement file");

    let addr = spawn_routes().await;
    let mut a_frames = open_sse(addr, "/api/v1/plugin/frames", "tenant-a").await;
    let mut b_frames = open_sse(addr, "/api/v1/plugin/frames", "tenant-b").await;

    let sup = Arc::new(
        PluginHostSupervisor::spawn_if_enabled(host_config())
            .expect("host spawned when experimental.plugins is on"),
    );
    register_host_supervisor(&sup);
    wait_for_pid(&sup, Duration::from_secs(20)).await;

    // BOTH tenants receive the shared-tier panel — from ONE shared execution. The
    // execution nonce is minted once in the single shared worker, so both feeds
    // carry the SAME value: had the shared work run once per tenant, they'd differ.
    let a_shared = read_until(&mut a_frames, "Shared Cache", Duration::from_secs(30)).await;
    let b_shared = read_until(&mut b_frames, "Shared Cache", Duration::from_secs(30)).await;
    let a_exec = extract_between(&a_shared, "exec: ", "<").expect("tenant A shared exec nonce");
    let b_exec = extract_between(&b_shared, "exec: ", "<").expect("tenant B shared exec nonce");
    assert!(!a_exec.is_empty(), "shared exec nonce must be non-empty");
    assert_eq!(
        a_exec, b_exec,
        "the shared-tier frame must come from ONE execution (same nonce on both feeds), got A={a_exec} B={b_exec}"
    );

    // The tenant tier is isolated: A sees only its own tenant-view frame, B only its
    // own — neither ever carries the other's tenant-tagged content.
    let a_tenant = read_until(&mut a_frames, "tenant: tenant-a", Duration::from_secs(30)).await;
    assert!(
        a_tenant.contains("Tenant View"),
        "tenant A must see its own tenant-tier panel"
    );
    let b_tenant = read_until(&mut b_frames, "tenant: tenant-b", Duration::from_secs(30)).await;
    assert!(
        b_tenant.contains("Tenant View"),
        "tenant B must see its own tenant-tier panel"
    );
    // Prove cross-tenant absence over a fresh window on each feed.
    let a_cross = count_in_window(&mut a_frames, "tenant: tenant-b", Duration::from_secs(2)).await;
    assert_eq!(
        a_cross, 0,
        "tenant A must NEVER receive tenant B's tenant-tier frames"
    );
    let b_cross = count_in_window(&mut b_frames, "tenant: tenant-a", Duration::from_secs(2)).await;
    assert_eq!(
        b_cross, 0,
        "tenant B must NEVER receive tenant A's tenant-tier frames"
    );

    sup.shutdown().await;
    let _ = std::fs::remove_file(enablement_file());
}
