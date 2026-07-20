// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for the experimental plugin **inbox** + **activity** card
//! transport (`GET /api/v1/plugin/inbox`, `GET /api/v1/plugin/activity`) —
//! Plugin-Framework X7b. Proves the REAL `ah-rest-server` routes serve a
//! host-ordered inbox card snapshot and a host-ordered/sanitized activity card
//! snapshot over SSE (rendered from the frozen `InboxModel` / `ActivityFeed`
//! host models), that the inbox route is `404` when `experimental.plugins` is off,
//! and that the COMMERCIAL activity route is `404` on an OSS deployment (the
//! payload is never fetched on OSS).
//!
//! Exercised over a real TCP socket against a live `axum::serve` instance built
//! from the same `plugin_frames::routes()` the production server mounts.

use std::time::Duration;

use ah_plugin_protocol::activity::{ActivityLimits, build_activity_feed};
use ah_plugin_protocol::extensions::DeploymentTier;
use ah_plugin_protocol::inbox::InboxModel;
use ah_plugin_protocol::messages::{ActivityItem, InboxAction, InboxItem};
use ah_rest_server::plugin_frames::{plugin_frame_hub, routes};
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn spawn(app: Router) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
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

fn action(id: &str, kind: &str) -> InboxAction {
    InboxAction {
        id: id.to_string(),
        label: id.to_string(),
        kind: kind.to_string(),
        href: None,
        confirm: false,
        extra: Default::default(),
    }
}

fn item(id: &str, kind: &str, urgency: &str, ts: u64, actions: Vec<InboxAction>) -> InboxItem {
    InboxItem {
        id: id.to_string(),
        kind: kind.to_string(),
        title: format!("title {id}"),
        body: String::new(),
        urgency: urgency.to_string(),
        actions,
        state: "pending".to_string(),
        links: vec![],
        ts,
        extra: Default::default(),
    }
}

#[tokio::test]
async fn serves_inbox_snapshot_over_sse_when_enabled() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"GET /api/v1/plugin/inbox HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n\r\n",
        )
        .await
        .unwrap();

    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200, got: {}",
        &headers.chars().take(200).collect::<String>()
    );
    assert!(headers.to_lowercase().contains("text/event-stream"));

    let mut model = InboxModel::new();
    model.upsert_agent_task(item("sess-1", "agent.needs-input", "high", 9, vec![]));
    model.upsert(
        "repo-stats:review-waiting",
        item(
            "review-github-102",
            "pr.review-requested",
            "high",
            5,
            vec![action("snooze", "snooze")],
        ),
    );
    assert!(plugin_frame_hub().push_inbox("t1", &model));

    let body = read_until(&mut stream, "repo-stats", Duration::from_secs(5)).await;
    assert!(
        body.contains("event: plugin.inbox.state"),
        "no inbox snapshot event line: {body}"
    );
    // Host-owned attribution: the plugin item is attributed to its plugin id and
    // the agent card is distinct.
    assert!(body.contains("\"source\":\"repo-stats\""));
    assert!(body.contains("\"source\":\"agent\""));
    assert!(body.contains("review-github-102"));
}

#[tokio::test]
async fn activity_route_is_not_found_on_oss() {
    // Flag on, but NOT commercial: the activity payload is never served on OSS.
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    std::env::remove_var("AH_PLUGIN_COMMERCIAL");
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /api/v1/plugin/activity HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let resp = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        resp.contains("HTTP/1.1 404"),
        "expected 404 on OSS, got: {}",
        &resp.chars().take(200).collect::<String>()
    );
}

#[tokio::test]
async fn serves_activity_snapshot_over_sse_when_commercial() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    std::env::set_var("AH_PLUGIN_COMMERCIAL", "1");
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"GET /api/v1/plugin/activity HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n\r\n",
        )
        .await
        .unwrap();

    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200 on commercial, got: {}",
        &headers.chars().take(200).collect::<String>()
    );

    let feed = build_activity_feed(
        DeploymentTier::commercial(),
        &ActivityLimits::default(),
        || {
            vec![(
                "work-activity:user-activity".to_string(),
                ActivityItem {
                    id: Some("act-1".to_string()),
                    kind: "review.performed".to_string(),
                    sort_key: 1,
                    ts: 10,
                    title: "\x1b[31m<b>Performed a review</b>".to_string(),
                    body: String::new(),
                    links: vec![],
                    frame: None,
                    extra: Default::default(),
                },
            )]
        },
    )
    .expect("commercial builds a feed");
    assert!(plugin_frame_hub().push_activity("t1", &feed));

    let body = read_until(&mut stream, "review.performed", Duration::from_secs(5)).await;
    assert!(
        body.contains("event: plugin.activity.state"),
        "no activity snapshot event line: {body}"
    );
    // Host-sanitized: no ANSI/markup survives into the served card.
    assert!(!body.contains('\u{1b}'));
    assert!(body.contains("Performed a review"));
}

#[tokio::test]
async fn inbox_route_is_not_found_when_disabled() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "0");
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /api/v1/plugin/inbox HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let resp = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        resp.contains("HTTP/1.1 404"),
        "expected 404 when disabled, got: {}",
        &resp.chars().take(200).collect::<String>()
    );
}
