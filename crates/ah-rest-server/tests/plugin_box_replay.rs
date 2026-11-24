// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PMON-M2, framework change (3), the real TUI box (PF-AREQ3,
//! `specs/Plugin-Framework.md` § Box size), the server's half: the boxes the
//! dashboard posts to `POST /api/v1/plugin/resize` reach the running host as
//! `contribution/resize` lines tagged with their tenant, the server keeps the
//! last box per tenant and contribution (the last report wins, whichever viewer
//! sent it), and a new host generation is told those boxes right after its
//! `hello`, and only after it.
//!
//! The supervised child is a stand-in host, a shell script that says `hello`
//! (or not), writes a generation marker into a capture file and then appends
//! every stdin line to it, so the test reads exactly what the supervisor
//! writes to each generation. (The real host's handling of the line is
//! `js-libs/plugin-host/tests/box-size.test.ts`.)
//!
//! Each test writes what it saw to its own log file under the system temp
//! directory and names it when it fails.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::plugin_frames::{DEFAULT_TENANT, routes};
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use axum::Router;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const PANEL: &str = "promotion-monitor:promotions";
const ORG_A: &str = "11111111-1111-1111-1111-111111111111";
const ORG_B: &str = "22222222-2222-2222-2222-222222222222";

/// A per-test log file under the system temp directory.
fn log_file(test: &str) -> PathBuf {
    std::env::temp_dir().join(format!("ah-rest-server-{test}-{}.log", std::process::id()))
}

/// The lines the stand-in host captured so far: the generation markers
/// (`{"gen": N}`) and the lines the supervisor wrote to its stdin.
fn captured(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("an NDJSON line"))
        .collect()
}

/// The `contribution/resize` lines written to generation `generation`, as
/// `(tenant, contribution, w, h)`.
fn boxes_of_generation(lines: &[Value], generation: u64) -> Vec<(Value, String, u64, u64)> {
    let mut current = 0;
    let mut out = Vec::new();
    for line in lines {
        if let Some(g) = line.get("gen").and_then(Value::as_u64) {
            current = g;
            continue;
        }
        if current == generation && line["method"] == "contribution/resize" {
            out.push((
                line["tenant"].clone(),
                line["params"]["contributionId"].as_str().unwrap_or_default().to_string(),
                line["params"]["box"]["w"].as_u64().unwrap_or_default(),
                line["params"]["box"]["h"].as_u64().unwrap_or_default(),
            ));
        }
    }
    out
}

async fn wait_for(what: &str, log: &Path, mut pred: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !pred() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(log).map(|m| m.len()).unwrap_or(0),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A supervisor whose child is `sh <script>`. Each generation bumps a counter
/// file, prints a `hello` on stdout when `hello` is set, appends `{"gen": N}`
/// to `capture` and then its stdin.
fn stand_in_host(dir: &Path, capture: &Path, hello: bool) -> PluginHostSupervisor {
    let script = dir.join("capture-host.sh");
    let counter = dir.join("generation");
    let hello_line = if hello {
        r#"printf '%s\n' '{"method":"hello","scope":"tenant","tenant":"t1","params":{"protocol":"1.2","plugins":[]}}'"#
    } else {
        ":"
    };
    std::fs::write(
        &script,
        format!(
            "n=$(( $(cat '{counter}' 2>/dev/null || echo 0) + 1 ))\n\
             echo \"$n\" > '{counter}'\n\
             printf '{{\"gen\": %s}}\\n' \"$n\" >> '{capture}'\n\
             {hello_line}\n\
             exec cat >> '{capture}'\n",
            counter = counter.display(),
            capture = capture.display(),
        ),
    )
    .expect("write stand-in host");
    PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir: dir.to_path_buf(),
        tsx_bin: PathBuf::from("/bin/sh"),
        serve_entry: script,
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(1),
    })
}

async fn spawn_routes() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", routes());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// Post a box as the dashboard does (`plugin_feed.rs` `post_resize`), as
/// tenant `tenant`.
async fn post_box(base: &str, tenant: &str, w: u16, h: u16) {
    assert_eq!(
        post_box_status(base, tenant, w, h).await,
        reqwest::StatusCode::ACCEPTED
    );
}

/// Post a box and return the route's status.
async fn post_box_status(base: &str, tenant: &str, w: u16, h: u16) -> reqwest::StatusCode {
    reqwest::Client::new()
        .post(format!("{base}/api/v1/plugin/resize"))
        .header("X-AH-Tenant", tenant)
        .json(&json!({ "contributionId": PANEL, "surface": "tui", "boxW": w, "boxH": h }))
        .send()
        .await
        .expect("post the box")
        .status()
}

/// A box is forwarded tagged with its tenant; after a reload the new
/// generation is told, right after its `hello`, the last box of each tenant's
/// contribution and nothing else.
#[tokio::test]
async fn a_new_host_generation_is_told_the_last_box_per_tenant_after_hello() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let log = log_file("plugin-box-replay");
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("stdin.ndjson");
    let base = spawn_routes().await;
    let sup = stand_in_host(dir.path(), &capture, true);

    wait_for("the first generation", &log, || {
        captured(&capture).iter().any(|l| l["gen"] == 1)
    })
    .await;

    // A viewer of org A in a 120-column terminal, then one of org B, then a
    // second viewer of org A in an 80-column one: the last box of org A wins.
    post_box(&base, ORG_A, 118, 6).await;
    post_box(&base, ORG_B, 60, 6).await;
    post_box(&base, ORG_A, 78, 6).await;
    // A box no plugin can lay out for is refused: neither forwarded nor kept.
    assert_eq!(
        post_box_status(&base, ORG_B, 0, 6).await,
        reqwest::StatusCode::BAD_REQUEST
    );
    wait_for("the three boxes forwarded", &log, || {
        boxes_of_generation(&captured(&capture), 1).len() == 3
    })
    .await;
    let forwarded = boxes_of_generation(&captured(&capture), 1);
    std::fs::write(&log, format!("generation 1: {forwarded:?}\n")).ok();
    assert_eq!(
        forwarded,
        vec![
            (json!(ORG_A), PANEL.to_string(), 118, 6),
            (json!(ORG_B), PANEL.to_string(), 60, 6),
            (json!(ORG_A), PANEL.to_string(), 78, 6),
        ],
        "each box forwarded as posted, tagged with its tenant; log: {}",
        log.display()
    );

    let pid = sup.child_pid();
    sup.reload().await;
    assert_ne!(sup.child_pid(), pid, "a new host generation");
    wait_for("the boxes replayed to generation 2", &log, || {
        boxes_of_generation(&captured(&capture), 2).len() >= 2
    })
    .await;
    // Ticks of the forwarding loop pass; nothing further arrives.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let replayed = boxes_of_generation(&captured(&capture), 2);
    std::fs::write(
        &log,
        format!("generation 1: {forwarded:?}\ngeneration 2: {replayed:?}\n"),
    )
    .ok();
    assert_eq!(
        replayed,
        vec![
            (json!(ORG_A), PANEL.to_string(), 78, 6),
            (json!(ORG_B), PANEL.to_string(), 60, 6),
        ],
        "the last box per tenant, once each; log: {}",
        log.display()
    );
    sup.shutdown().await;
}

/// Post a box the way a dashboard with no tenant configured does (no
/// `AH_PLUGIN_TENANT`, so no `X-AH-Tenant`), on the unauthenticated path.
async fn post_untagged_box(base: &str, w: u16, h: u16) {
    let status = reqwest::Client::new()
        .post(format!("{base}/api/v1/plugin/resize"))
        .json(&json!({ "contributionId": PANEL, "surface": "tui", "boxW": w, "boxH": h }))
        .send()
        .await
        .expect("post the box")
        .status();
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
}

/// A box posted with no tenant on the unauthenticated path belongs to the
/// default tenant, as the route's tenant resolution says
/// (`specs/Plugin-Framework.md` § Shared and Tenant Tiers, "Routing +
/// authorization": "defaulting to `t1` when none is present") and as the TUI
/// frame stream that viewer reads is the default tenant's: it is forwarded and
/// replayed tagged `t1`, never untagged (which the host would hand to every
/// tenant's worker of the plugin), and a tenant-tagged box stays its tenant's.
#[tokio::test]
async fn an_untagged_box_is_forwarded_and_replayed_as_the_default_tenants() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let log = log_file("plugin-box-untagged");
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("stdin.ndjson");
    let base = spawn_routes().await;
    let sup = stand_in_host(dir.path(), &capture, true);
    wait_for("the first generation", &log, || {
        captured(&capture).iter().any(|l| l["gen"] == 1)
    })
    .await;

    post_untagged_box(&base, 118, 6).await;
    post_box(&base, ORG_A, 60, 6).await;
    wait_for("the two boxes forwarded", &log, || {
        boxes_of_generation(&captured(&capture), 1).len() == 2
    })
    .await;
    let forwarded = boxes_of_generation(&captured(&capture), 1);
    std::fs::write(&log, format!("generation 1: {forwarded:?}\n")).ok();
    assert_eq!(
        forwarded,
        vec![
            (json!(DEFAULT_TENANT), PANEL.to_string(), 118, 6),
            (json!(ORG_A), PANEL.to_string(), 60, 6),
        ],
        "the untagged box is the default tenant's; log: {}",
        log.display()
    );

    sup.reload().await;
    wait_for("the boxes replayed to generation 2", &log, || {
        boxes_of_generation(&captured(&capture), 2).len() >= 2
    })
    .await;
    let mut replayed = boxes_of_generation(&captured(&capture), 2);
    std::fs::write(
        &log,
        format!("generation 1: {forwarded:?}\ngeneration 2: {replayed:?}\n"),
    )
    .ok();
    replayed.sort_by(|a, b| a.0.to_string().cmp(&b.0.to_string()));
    let mut expected = vec![
        (json!(DEFAULT_TENANT), PANEL.to_string(), 118, 6),
        (json!(ORG_A), PANEL.to_string(), 60, 6),
    ];
    expected.sort_by(|a, b| a.0.to_string().cmp(&b.0.to_string()));
    assert_eq!(
        replayed,
        expected,
        "replayed tagged; log: {}",
        log.display()
    );
    sup.shutdown().await;
}

/// Negative control: a generation that never says `hello` is told no box,
/// neither a kept one nor a newly posted one.
#[tokio::test]
async fn a_host_that_never_says_hello_is_told_no_box() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let log = log_file("plugin-box-no-hello");
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("stdin.ndjson");
    let base = spawn_routes().await;
    post_box(&base, ORG_A, 118, 6).await;
    let sup = stand_in_host(dir.path(), &capture, false);
    wait_for("the generation", &log, || {
        captured(&capture).iter().any(|l| l["gen"] == 1)
    })
    .await;
    post_box(&base, ORG_A, 78, 6).await;
    // Many 50 ms forwarding ticks.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let lines = captured(&capture);
    std::fs::write(&log, format!("{lines:?}\n")).ok();
    assert!(
        boxes_of_generation(&lines, 1).is_empty(),
        "no box before the handshake; log: {}",
        log.display()
    );
    sup.shutdown().await;
}
