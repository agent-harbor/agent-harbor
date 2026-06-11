// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Scheduled Tasks validate-schedule +
//! next-fires REST endpoints (Phase S.3).  Lives in a separate file
//! from `scheduled_tasks_rest.rs` so the S.2 CRUD suite stays
//! focused on the canonical lifecycle.

use std::sync::atomic::{AtomicU64, Ordering};

use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_st_validate_rest_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct BootHarness {
    addr: String,
    serve: tokio::task::JoinHandle<()>,
    _config: ServerConfig,
}

impl Drop for BootHarness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

async fn boot_server() -> BootHarness {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    BootHarness {
        addr,
        serve,
        _config: config,
    }
}

// ---------------------------------------------------------------------------
// validate_schedule_endpoint_returns_5_fires (S.3 verification entry)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn validate_schedule_endpoint_returns_5_fires() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let url = format!("http://{}/api/v1/scheduled-tasks/validate-schedule", h.addr);

    // 1) cron body.
    let body = json!({
        "schedule": {
            "trigger": { "kind": "cron", "expression": "0 * * * *" },
            "timezone": "UTC",
            "jitter_secs": 0
        },
        "after": "2026-01-01T00:30:00Z",
        "count": 5
    });
    let resp = http.post(&url).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let payload: Value = resp.json().await.unwrap();
    let fires = payload["next_fires"].as_array().expect("array");
    assert_eq!(fires.len(), 5);
    assert_eq!(
        fires[0].as_str(),
        Some("2026-01-01T01:00:00Z"),
        "first fire should be top of next hour; payload: {payload}",
    );
    assert_eq!(payload["parsed"]["timezone"].as_str(), Some("UTC"));

    // 2) interval body.
    let body = json!({
        "schedule": {
            "trigger": { "kind": "interval", "every_secs": 1800 },
            "timezone": "UTC",
            "jitter_secs": 0
        },
        "after": "2026-01-01T00:00:00Z",
        "count": 5
    });
    let resp = http.post(&url).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let payload: Value = resp.json().await.unwrap();
    let fires = payload["next_fires"].as_array().unwrap();
    assert_eq!(fires.len(), 5);
    // 30-min steps from 00:00 UTC.
    assert_eq!(fires[0].as_str(), Some("2026-01-01T00:30:00Z"));
    assert_eq!(fires[4].as_str(), Some("2026-01-01T02:30:00Z"));

    // 3) RRULE body.
    let body = json!({
        "schedule": {
            "trigger": { "kind": "r_rule", "rule": "FREQ=WEEKLY;BYDAY=MO" },
            "timezone": "UTC",
            "jitter_secs": 0
        },
        "after": "2026-01-01T00:00:00Z",
        "count": 5
    });
    let resp = http.post(&url).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let payload: Value = resp.json().await.unwrap();
    let fires = payload["next_fires"].as_array().unwrap();
    assert_eq!(fires.len(), 5);
    // Each must be a Monday in 2026; they should be 7 days apart.
    use chrono::{DateTime, Datelike, Utc, Weekday};
    let parse = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
    for w in fires.windows(2) {
        let a = parse(w[0].as_str().unwrap());
        let b = parse(w[1].as_str().unwrap());
        assert_eq!((b - a).num_days(), 7, "weekly cadence broken");
    }
    for f in fires {
        let dt = parse(f.as_str().unwrap());
        assert_eq!(dt.weekday(), Weekday::Mon, "expected Monday; got {dt}");
    }

    // Echoed parsed shape carries jitter_secs and timezone.
    assert_eq!(payload["parsed"]["timezone"].as_str(), Some("UTC"));
    assert_eq!(payload["parsed"]["jitter_secs"].as_u64(), Some(0));
}

// ---------------------------------------------------------------------------
// validate_schedule_invalid_cron_returns_400
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn validate_schedule_invalid_cron_returns_400() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let url = format!("http://{}/api/v1/scheduled-tasks/validate-schedule", h.addr);

    // @reboot is rejected by the parser as UnsupportedAlias.
    let body = json!({
        "schedule": {
            "trigger": { "kind": "cron", "expression": "@reboot" },
            "timezone": "UTC"
        }
    });
    let resp = http.post(&url).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
    let payload: Value = resp.json().await.unwrap();
    assert_eq!(
        payload["error"].as_str(),
        Some("scheduled_task_schedule_invalid")
    );
    assert_eq!(payload["kind"].as_str(), Some("UnsupportedAlias"));

    // Unknown timezone.
    let body = json!({
        "schedule": {
            "trigger": { "kind": "cron", "expression": "0 * * * *" },
            "timezone": "Africa/Atlantis"
        }
    });
    let resp = http.post(&url).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
    let payload: Value = resp.json().await.unwrap();
    assert_eq!(payload["kind"].as_str(), Some("UnknownTimezone"));
}

// ---------------------------------------------------------------------------
// next_fires_endpoint_404_on_unknown_id
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn next_fires_endpoint_404_on_unknown_id() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let resp = http
        .get(format!(
            "http://{}/api/v1/scheduled-tasks/does-not-exist/next-fires",
            h.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// next_fires_endpoint_respects_count_query
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn next_fires_endpoint_respects_count_query() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    // Create a task first.
    let create_body = json!({
        "name": "preview-me",
        "schedule": {
            "trigger": { "kind": "cron", "expression": "0 * * * *" },
            "timezone": "UTC",
            "jitter_secs": 0
        },
        "target": {
            "kind": "task",
            "task_payload_json": { "prompt": "x" }
        }
    });
    let resp = http.post(&base).json(&create_body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();

    // Default count = 5.
    let resp = http.get(format!("{base}/{id}/next-fires")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let fires = body.as_array().expect("array");
    assert_eq!(fires.len(), 5);

    // count=10 honored.
    let resp = http.get(format!("{base}/{id}/next-fires?count=10")).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body.as_array().unwrap().len(), 10);

    // count=1000 capped at 100.
    let resp = http.get(format!("{base}/{id}/next-fires?count=1000")).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body.as_array().unwrap().len(), 100);
}
