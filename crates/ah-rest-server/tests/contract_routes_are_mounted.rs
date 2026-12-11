// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The published contract never promises a route the server does not serve
//! (`specs/REST-Service/API.md` § Health and Version, the proposed amendment
//! of 2026-11-30; Note 727, gap (c) of a client's session-driving gap
//! analysis).
//!
//! The contract crate declares the routes a client drives a session with
//! (`ah_rest_api_contract::openapi_schema()`, which
//! `public-repo/api/openapi.json` is dumped from). Each path and method it
//! declares is sent to a real server (`Server::with_state` over
//! `DefaultServerDependencies`), with ids no session has. A mounted route
//! answers anything but axum's own refusals: `405` (the path is mounted but
//! not for this method) or a `404` with an empty body (no route matched; a
//! handler's not-found carries a problem document).
//!
//! Run: `cargo nextest run -p ah-rest-server --test contract_routes_are_mounted`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::time::Duration;

use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-contract-routes");
        std::fs::create_dir_all(&dir).expect("log dir");
        Self {
            path: dir.join(format!("{test}-{}.log", uuid::Uuid::new_v4().simple())),
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A path of the contract with each `{parameter}` filled by an id no
/// session, request or item has.
fn concrete(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').map(|i| open + i).expect("closed parameter");
        out.push_str("no-such-id");
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Every path and method the published contract declares is mounted on the
/// server. Vacuity guard: the contract declares at least ten operations, and
/// the negative control (a path the server does not have) reads as not
/// mounted by the same rule.
///
/// @tag ah-rest-server openapi
/// @spec specs/REST-Service/API.md#health-and-version
#[tokio::test(flavor = "multi_thread")]
async fn every_route_the_published_contract_declares_is_mounted() {
    let mut log = TestLog::new("contract_routes");
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("server.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let client = reqwest::Client::new();

    // Whether `method path` reaches a handler.
    let mounted = |method: String, path: String| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let method =
                reqwest::Method::from_bytes(method.to_uppercase().as_bytes()).expect("method");
            let request = client
                .request(method.clone(), format!("{base}{path}"))
                .header("content-type", "application/json")
                .body(if method == reqwest::Method::GET {
                    ""
                } else {
                    "{}"
                });
            // A stream answers its headers and then holds the connection:
            // only the status and the first bytes are read.
            let response = tokio::time::timeout(Duration::from_secs(20), request.send())
                .await
                .expect("an answer within 20 s")
                .expect("a response");
            let status = response.status();
            let body = tokio::time::timeout(Duration::from_secs(2), response.bytes())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let reached = status != reqwest::StatusCode::METHOD_NOT_ALLOWED
                && !(status == reqwest::StatusCode::NOT_FOUND && body.is_empty());
            (
                reached,
                format!("{method} {path} -> {status} ({} body bytes)", body.len()),
            )
        }
    };

    let control = mounted("get".into(), "/api/v1/no-such-route".into()).await;
    log.record(format!("control: {}", control.1));
    assert!(!control.0, "negative control: {}", control.1);

    let contract = serde_json::to_value(ah_rest_api_contract::openapi_schema()).expect("contract");
    let paths = contract.pointer("/paths").and_then(|p| p.as_object()).expect("paths");
    let mut operations = 0;
    let mut not_mounted = Vec::new();
    for (path, item) in paths {
        for method in ["get", "post", "put", "patch", "delete"] {
            if item.get(method).is_none() {
                continue;
            }
            operations += 1;
            let (reached, line) = mounted(method.to_string(), concrete(path)).await;
            log.record(line.clone());
            if !reached {
                not_mounted.push(line);
            }
        }
    }
    assert!(
        operations >= 10,
        "vacuity guard: the contract declares {operations} operations; log: {}",
        log.path.display()
    );
    assert!(
        not_mounted.is_empty(),
        "the contract declares routes the server does not mount: {not_mounted:#?}; log: {}",
        log.path.display()
    );
    serving.abort();
}

/// The stack of a thread serving a request in a test: a `#[tokio::test]`
/// thread, which serves its own server's requests, gets the 2 MiB that std
/// gives a spawned thread.
const REQUEST_THREAD_STACK: usize = 2 * 1024 * 1024;

/// The served document, with the contract's routes merged in, is served
/// from a thread with a request thread's stack (Note 873: the document
/// built on that thread overflowed it in a debug build, aborting
/// `extensions_rest_lifecycle`). Vacuity guard: the document served lists
/// a route only the contract declares.
///
/// @tag ah-rest-server openapi
/// @spec specs/REST-Service/API.md#health-and-version
#[test]
fn the_served_document_is_served_from_a_request_threads_stack() {
    let serve_and_fetch = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime");
        runtime.block_on(async {
            let mut log = TestLog::new("served_document_stack");
            let temp = tempfile::tempdir().expect("tempdir");
            let config = ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("addr"),
                database_path: temp.path().join("server.sqlite").to_string_lossy().to_string(),
                recordings_dir: Some(temp.path().join("recordings")),
                ..ServerConfig::default()
            };
            let deps =
                DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
            let server = Server::with_state(config, deps.into_state()).await.expect("server");
            let bound = server.bind().await.expect("bind");
            let base = format!("http://{}", bound.local_addr());
            let serving = tokio::spawn(async move {
                let _ = bound.serve().await;
            });
            let response = tokio::time::timeout(
                Duration::from_secs(60),
                reqwest::get(format!("{base}/api/v1/openapi.json")),
            )
            .await
            .expect("an answer within 60 s")
            .expect("a response");
            let status = response.status();
            let document: serde_json::Value = response.json().await.unwrap_or_default();
            let paths = document.pointer("/paths").and_then(|p| p.as_object());
            log.record(format!(
                "{status}, {} paths",
                paths.map_or(0, serde_json::Map::len)
            ));
            serving.abort();
            assert!(status.is_success(), "{status}; log: {}", log.path.display());
            assert!(
                paths.is_some_and(|p| p.contains_key("/api/v1/sessions/{id}/prompt")),
                "vacuity guard: the served document lacks the contract's routes; log: {}",
                log.path.display()
            );
        });
    };
    std::thread::Builder::new()
        .name("request-thread-stack".to_string())
        .stack_size(REQUEST_THREAD_STACK)
        .spawn(serve_and_fetch)
        .expect("a thread")
        .join()
        .expect("the document was served");
}
