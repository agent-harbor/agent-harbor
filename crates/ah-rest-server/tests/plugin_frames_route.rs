// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for the experimental plugin panel frame transport
//! (`GET /api/v1/plugin/frames`, `POST /api/v1/plugin/events`) — Plugin-Framework
//! X7a. Proves the REAL `ah-rest-server` route serves a plugin `panel/web/frame`
//! over SSE in the frozen wire format (mounting `plugin_frame_relay`), accepts a
//! `contribution/event`, and is `404` when `experimental.plugins` is off.
//!
//! The transport is exercised over a real TCP socket against a live `axum::serve`
//! instance built from the same `plugin_frames::routes()` the production server
//! mounts.

use std::time::Duration;

use ah_plugin_protocol::messages::PanelWebFrameParams;
use ah_rest_server::plugin_frames::{plugin_frame_hub, routes};
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn sample_frame() -> PanelWebFrameParams {
    PanelWebFrameParams {
        contribution_id: "repo-stats:repo-overview".to_string(),
        viewer: Some("viewer-1".to_string()),
        html: "<section data-ah-panel=\"repo-overview\"><h3>Repository Stats</h3>\
               <p class=\"providers\">providers: github</p><p>Hello, Panel!</p></section>"
            .to_string(),
        morph: Some("outer".to_string()),
        span: None,
        extra: Default::default(),
    }
}

async fn spawn(app: Router) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Read from the socket until `needle` appears or the deadline elapses.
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
            Ok(Ok(0)) => break, // EOF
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

#[tokio::test]
async fn serves_web_frame_over_sse_when_enabled() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"GET /api/v1/plugin/frames HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n\r\n",
        )
        .await
        .unwrap();

    // Wait for the response headers so the handler has subscribed before we push.
    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200, got: {}",
        &headers.chars().take(200).collect::<String>()
    );
    assert!(headers.to_lowercase().contains("text/event-stream"));

    // Now relay a plugin frame to the default tenant (the route with no
    // `X-AH-Tenant` header resolves to `t1`); it must arrive on the stream.
    assert!(plugin_frame_hub().push_web_frame(&["t1".to_string()], &sample_frame()));

    let body = read_until(&mut stream, "Hello, Panel!", Duration::from_secs(5)).await;
    assert!(
        body.contains("event: plugin.panel.web.frame"),
        "no demux event line: {body}"
    );
    assert!(body.contains("repo-stats:repo-overview"));
    assert!(body.contains("providers: github"));
    assert!(body.contains("Hello, Panel!"));
}

#[tokio::test]
async fn accepts_contribution_event_when_enabled() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    // Start from a clean buffer.
    let _ = plugin_frame_hub().drain_events();
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let payload = r#"{"contributionId":"repo-stats:repo-overview","surface":"web","type":"action","name":"refresh"}"#;
    let req = format!(
        "POST /api/v1/plugin/events HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();

    let resp = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        resp.contains("HTTP/1.1 202"),
        "expected 202, got: {}",
        &resp.chars().take(200).collect::<String>()
    );

    let drained = plugin_frame_hub().drain_events();
    assert!(
        drained.iter().any(|e| e.name.as_deref() == Some("refresh")
            && e.contribution_id == "repo-stats:repo-overview"),
        "event not recorded: {drained:?}"
    );
}

#[tokio::test]
async fn frames_route_is_not_found_when_disabled() {
    // The env override is authoritative: definitively off, regardless of config.
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "0");
    let addr = spawn(Router::<()>::new().nest("/api/v1", routes())).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /api/v1/plugin/frames HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let resp = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        resp.contains("HTTP/1.1 404"),
        "expected 404 when disabled, got: {}",
        &resp.chars().take(200).collect::<String>()
    );
}
