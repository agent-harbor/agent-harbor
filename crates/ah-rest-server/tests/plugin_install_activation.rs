// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **X8c** verification: installing an extra into a DEPLOYED,
//! running server BOTH lands its bundled agent skills into `ah-agents` (X7d) AND
//! makes its plugin LIVE in the already-running supervised host (X8a) — its
//! panel/inbox appear over the existing live feed with no restart the test
//! pre-seeded — and disabling it reverses both halves (frames stop, skills gone).
//!
//! This exercises the REAL production glue end-to-end: a temp copy of the X5
//! base plugin set is served by a REAL supervised `tsx serve.ts` host; the target
//! `x8c-live` plugin is absent from that base, so its unique marker is absent from
//! the live SSE feed. [`install_extra`] then stages the plugin into the host's
//! plugins dir, lands its skills, and reloads the host — after which the marker
//! appears LIVE on the same `/api/v1/plugin/{frames,inbox}` SSE. [`disable_extra`]
//! removes the skills + plugin and reloads, and the marker no longer appears.

mod plugin_host_support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agents::skill_capable_agents;
use ah_plugin_protocol::marketplace::ExtraBundle;
use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_rest_server::plugin_install::{disable_extra, install_extra};
use axum::Router;
use serde_json::json;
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

fn load_bundle() -> ExtraBundle {
    let text = std::fs::read_to_string(extra_dir().join("ah-extra.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    ExtraBundle::parse(&value).expect("valid extra bundle")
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
/// the installer can add/remove plugins under it and reload the running host.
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

async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", routes());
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

/// X8c — installing an extra lands its agent skills AND makes its plugin live in
/// the running host; disabling it reverses both.
#[tokio::test]
async fn test_install_activates_plugin_end_to_end() {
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

    // Point the server-side host resolution at the temp copy + real host.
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
    // Long-lived subscriptions opened BEFORE the host emits so the broadcast
    // reaches them (the hub does not replay to late subscribers).
    let mut frames = open_sse(addr, "/api/v1/plugin/frames").await;
    let mut inbox = open_sse(addr, "/api/v1/plugin/inbox").await;

    let sup = PluginHostSupervisor::spawn_if_enabled(host_config(&plugins_dir))
        .expect("host is spawned when experimental.plugins is on");
    wait_for_pid(&sup, Duration::from_secs(20)).await;

    // ---- BEFORE install: base feed is live, target marker is ABSENT -----------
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

    // ---- INSTALL via the production activation flow ---------------------------
    let agents_root = tmp.path().join("agent-home");
    let bundle = load_bundle();
    let config = json!({ "experimental": { "plugins": true } });
    let installed = install_extra(
        Some(&sup),
        &config,
        &plugins_dir,
        &extra_dir(),
        &bundle,
        skill_capable_agents(),
        &agents_root,
    )
    .await
    .expect("install succeeds")
    .expect("install is active when the flag is on");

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
    // (the running host reloaded + re-discovered it — not a caller-seeded restart).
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
        "the installed plugin's panel must appear LIVE on the frames feed"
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

    // ---- DISABLE: reconcile skills + drop the plugin from the running host ----
    disable_extra(Some(&sup), &installed).await.expect("disable succeeds");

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

/// X8c — flag OFF: the install activation path is strictly inert. Nothing is
/// staged, nothing lands, and `install_extra` returns `None`.
#[tokio::test]
async fn test_install_activation_inert_when_flag_off() {
    let tmp = tempfile::tempdir().unwrap();
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let agents_root = tmp.path().join("agent-home");
    let bundle = load_bundle();

    // Flag off via the resolved config (no host, no supervisor needed).
    let config = json!({ "experimental": { "plugins": false } });
    let result = install_extra(
        None,
        &config,
        &plugins_dir,
        &extra_dir(),
        &bundle,
        skill_capable_agents(),
        &agents_root,
    )
    .await
    .expect("inert install does not error");

    assert!(
        result.is_none(),
        "with experimental.plugins off, install_extra is a strict no-op"
    );
    assert!(
        !plugins_dir.join("x8c-live").exists(),
        "flag-off install must stage no plugin package"
    );
    assert!(
        !agents_root.exists(),
        "flag-off install must land no agent skills"
    );
}
