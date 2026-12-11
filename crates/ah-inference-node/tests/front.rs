// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the key-checking front (Inference-Node.md IN-AREQ9).
//!
//! **Why a fixture backend.** The front's contract is with any HTTP engine:
//! on a node reachable from the network it fronts every engine, those with no
//! key check of their own (the talker, Kokoro-FastAPI) and those whose check
//! leaves endpoints open (llama-server's health and model list). A real
//! engine would need its model and GPU; the behaviour under test is the
//! front's: refuse without the key and forward nothing, pass a keyed request
//! through byte for byte, including a long-lived upgraded connection. The
//! backend here is a small axum server on loopback that records what reached
//! it; the front is the production code.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_inference_node::front::run_front;

async fn backend() -> (u16, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let app = axum::Router::new().route(
        "/health",
        axum::routing::get(move || {
            h.fetch_add(1, Ordering::SeqCst);
            async { "{\"status\":\"ok\"}" }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, hits)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test]
async fn the_front_refuses_without_the_key_and_passes_keyed_requests_through() {
    let (internal, hits) = backend().await;
    let public = free_port();
    let (_tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(run_front(
        "127.0.0.1".into(),
        public,
        internal,
        Arc::new("s3cret".into()),
        rx,
    ));
    // Wait for the front to listen.
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", public)).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let http = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{public}/health");

    let none = http.get(&url).send().await.unwrap();
    assert_eq!(none.status(), 401);
    assert_eq!(none.headers()["www-authenticate"], "Bearer");
    let wrong = http.get(&url).bearer_auth("s3creT").send().await.unwrap();
    assert_eq!(wrong.status(), 401);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "nothing reaches the engine without the key"
    );

    let right = http.get(&url).bearer_auth("s3cret").send().await.unwrap();
    assert_eq!(right.status(), 200);
    assert_eq!(right.text().await.unwrap(), "{\"status\":\"ok\"}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unreachable_engine_answers_502() {
    let public = free_port();
    let internal = free_port(); // nothing listens there
    let (_tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(run_front(
        "127.0.0.1".into(),
        public,
        internal,
        Arc::new("k".into()),
        rx,
    ));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", public)).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let r = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{public}/health"))
        .bearer_auth("k")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 502);
}

/// IN-AREQ9 for an engine whose own key check leaves endpoints open:
/// llama-server answers `/health`, `/v1/health`, `/models` and `/v1/models`
/// without its `--api-key`. Behind the front, each of them is refused without
/// the key, and none of those requests reaches the engine.
#[tokio::test]
async fn the_endpoints_llama_server_leaves_open_are_refused_without_the_key() {
    const OPEN: [&str; 4] = ["/health", "/v1/health", "/models", "/v1/models"];
    let hits = Arc::new(AtomicUsize::new(0));
    let mut app = axum::Router::new();
    for path in OPEN {
        let h = hits.clone();
        app = app.route(
            path,
            axum::routing::get(move || {
                h.fetch_add(1, Ordering::SeqCst);
                async { "{\"models\":[{\"name\":\"fixture\"}]}" }
            }),
        );
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let public = free_port();
    let (_tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(run_front(
        "127.0.0.1".into(),
        public,
        internal,
        Arc::new("s3cret".into()),
        rx,
    ));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", public)).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let http = reqwest::Client::new();
    for path in OPEN {
        let url = format!("http://127.0.0.1:{public}{path}");
        let none = http.get(&url).send().await.unwrap();
        assert_eq!(none.status(), 401, "{path} without the key");
        let wrong = http.get(&url).bearer_auth("wrong").send().await.unwrap();
        assert_eq!(wrong.status(), 401, "{path} with a wrong key");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing reached the engine");
    for path in OPEN {
        let url = format!("http://127.0.0.1:{public}{path}");
        let right = http.get(&url).bearer_auth("s3cret").send().await.unwrap();
        assert_eq!(right.status(), 200, "{path} with the key");
    }
    assert_eq!(hits.load(Ordering::SeqCst), OPEN.len());
}
