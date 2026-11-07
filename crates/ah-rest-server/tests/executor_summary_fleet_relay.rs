// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DAPP-AREQ3 (`specs/Agent-Harbor-GUI.md` § "The App Works and Shows the
//! Fleet"): a daemon connected to a hub counts the hub's executors in its
//! executor summary, so the desktop app's badge shows what the hub's WebUI
//! shows instead of "No executors".
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`)
//! serves `GET /api/v1/executors/summary` through its real router. The one
//! stand-in is the [`FleetUpstream`] the daemon runtime installs: the real
//! one (`ah_server::fleet_tasks::UpstreamBroker`) reads the hub over the
//! daemon's pooled connection, which needs a running hub and the daemon's
//! connection pool; its `executor_summary` is the one-line
//! `RestClient::get_executor_summary` call (`?scope=local`), and the live check of the plan
//! (`milestones/2026-11-05-macOS-App-Packaging-and-Fleet-View.milestones.org`)
//! covers it against the real hub. The stand-in answers like four hubs: one
//! with executors, one that refuses, one that never answers, one offline.
//!
//! Run: `just test-rust-package-focused ah-rest-server executor_summary_fleet_relay`

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, ExecutorSummaryResponse, FleetServer,
    OsExecutorCount,
};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    fleet_upstream::{FleetUpstream, FleetUpstreamError},
};
use async_trait::async_trait;
use serde_json::Value;

/// Four connected servers: `hub` answers with 9 executors (7 available),
/// `refusing` fails, `silent` never answers, `down` is offline in the
/// daemon's pool and must not be asked at all.
struct ThreeHubs;

fn os(total: usize, available: usize) -> OsExecutorCount {
    OsExecutorCount { total, available }
}

#[async_trait]
impl FleetUpstream for ThreeHubs {
    fn servers(&self) -> Vec<FleetServer> {
        ["hub", "refusing", "silent", "down"]
            .into_iter()
            .map(|name| FleetServer {
                name: name.to_string(),
                url: format!("http://{name}.invalid:39030"),
                state: if name == "down" { "offline" } else { "online" }.to_string(),
            })
            .collect()
    }

    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    async fn executor_summary(
        &self,
        server: &str,
    ) -> Result<ExecutorSummaryResponse, FleetUpstreamError> {
        match server {
            "hub" => Ok(ExecutorSummaryResponse {
                total: 9,
                available: 7,
                by_os: HashMap::from([
                    ("linux".to_string(), os(6, 5)),
                    ("macos".to_string(), os(3, 2)),
                ]),
                // What `?scope=local` answers: no servers of its own.
                servers: Vec::new(),
            }),
            "down" => panic!("an offline server must not be asked"),
            "silent" => {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Err(FleetUpstreamError::UnknownServer(server.to_string()))
            }
            _ => Err(FleetUpstreamError::UnknownServer(server.to_string())),
        }
    }

    async fn create_task(
        &self,
        server: &str,
        _request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }
}

async fn summary_from(upstream: Option<Arc<dyn FleetUpstream>>, query: &str) -> (Value, Duration) {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    if let Some(upstream) = upstream {
        config.fleet_upstream.install(upstream);
    }
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let started = Instant::now();
    let response = reqwest::get(format!("{base}/api/v1/executors/summary{query}"))
        .await
        .expect("request");
    let elapsed = started.elapsed();
    assert_eq!(response.status(), 200, "summary status");
    let body: Value = response.json().await.expect("json");
    handle.abort();
    (body, elapsed)
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_summary_counts_the_connected_hubs_executors() {
    let (body, elapsed) = summary_from(Some(Arc::new(ThreeHubs)), "").await;

    // The hub's own counts.
    assert_eq!(body["total"], 9, "{body}");
    assert_eq!(body["available"], 7, "{body}");
    assert_eq!(
        body["byOs"]["linux"],
        serde_json::json!({ "total": 6, "available": 5 }),
        "{body}"
    );
    assert_eq!(
        body["byOs"]["macos"],
        serde_json::json!({ "total": 3, "available": 2 }),
        "{body}"
    );

    // Every connected server listed, by name; those that could not be asked
    // with their reason and no counts.
    let servers = body["servers"].as_array().expect("servers");
    let names: Vec<&str> = servers.iter().map(|s| s["server"].as_str().unwrap()).collect();
    assert_eq!(names, ["down", "hub", "refusing", "silent"], "{body}");
    assert_eq!(servers[0]["error"], "the server is offline", "{body}");
    assert_eq!(servers[1]["total"], 9);
    assert!(servers[1].get("error").is_none(), "{body}");
    assert!(
        servers[2]["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{body}"
    );
    assert_eq!(servers[2]["total"], 0);
    assert_eq!(servers[3]["error"], "no answer within 3 s", "{body}");

    // A server that never answers delays the badge by the timeout, not more.
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_connected_to_none_keeps_the_old_shape() {
    let (body, _) = summary_from(None, "").await;
    assert_eq!(body["total"], 0, "{body}");
    assert!(body.get("servers").is_none(), "{body}");
}

/// What one daemon asks another for: its own executors, without asking its
/// connected servers in turn, so two daemons connected to each other never
/// ask each other in a loop and a shared hub is counted once.
#[tokio::test(flavor = "multi_thread")]
async fn the_local_scope_asks_no_connected_server() {
    let (body, elapsed) = summary_from(Some(Arc::new(ThreeHubs)), "?scope=local").await;
    assert_eq!(body["total"], 0, "{body}");
    assert!(body.get("servers").is_none(), "{body}");
    // The silent server was not asked, so nothing waited for it.
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
}
