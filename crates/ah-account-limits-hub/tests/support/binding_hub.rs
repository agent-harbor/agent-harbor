// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub fixture of the milestone EWS10 tests
//! (`tests/latest_binding.rs`, `tests/binding_version_matrix.rs`): a real
//! `ah-rest-server` hub (`RestHarness`: the real route, credential check,
//! store and migrations over a real database) on a loopback port, a remote
//! proxy's service token stored the way `POST /api/v1/llm-proxy/service-tokens`
//! stores one, and plain HTTP to the ingest and answer routes. Nothing here is
//! a mock. Every account, token and device is an invented fixture.

#![allow(dead_code)]

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_local_db::{DEFAULT_TENANT_ID, Database};
use ah_rest_api_contract::{AccountBindingUpload, AccountLimitObservationsBatch};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A per-test log (agent-harbor `AGENTS.md` § Test writing guidelines): every
/// request and answer is written to a unique file, whose path is printed only
/// when the test fails.
pub struct Log {
    file: std::fs::File,
    path: PathBuf,
}

impl Log {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-account-limits-hub-test-logs");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{name}-{}-{}.log", std::process::id(), now_ms()));
        let file = std::fs::File::create(&path).expect("create the log file");
        Self { file, path }
    }

    pub fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A running hub.
pub struct Hub {
    pub harness: RestHarness,
}

/// Start a hub over a fresh database.
pub async fn start_hub() -> Hub {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    Hub {
        harness: RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await,
    }
}

impl Hub {
    pub fn db(&self) -> &Database {
        &self.harness.db
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}/api/v1/account-limits{path}", self.harness.rest_url)
    }

    /// Store a remote proxy's service token with `scopes` in the default
    /// organization and return `(Authorization value, the device the hub
    /// files its batches under: proxy:<token id>)`.
    pub async fn proxy_token(&self, scopes: &str) -> (String, String) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let value = format!("ahps_ews10-invented-proxy-token-{}-{n}", std::process::id());
        let token_id = format!("ews10-proxy-token-{}-{n}", std::process::id());
        let digest = ah_rest_server::handlers::llm_proxy::token_sha256(&value);
        ah_local_db::LlmProxyStore::new(self.db().pool())
            .insert_service_token(&ah_local_db::NewProxyToken {
                token_id: &token_id,
                org_id: DEFAULT_TENANT_ID,
                kind: ah_local_db::ProxyTokenKind::Service,
                token_sha256: &digest,
                device_id: None,
                label: Some("ews10-proxy"),
                user_id: None,
                created_at: now_ms(),
                expires_at: None,
                scopes,
            })
            .await
            .expect("store a service token");
        (format!("Bearer {value}"), format!("proxy:{token_id}"))
    }

    /// POST `body` (any JSON) to the ingest route; `(status, body)`.
    pub async fn post_json(&self, authorization: &str, body: &serde_json::Value) -> (u16, String) {
        let response = reqwest::Client::new()
            .post(self.url("/observations:batch"))
            .header(reqwest::header::AUTHORIZATION, authorization)
            .json(body)
            .send()
            .await
            .expect("post a batch");
        let status = response.status().as_u16();
        (status, response.text().await.expect("the answer body"))
    }

    /// POST a typed batch to the ingest route.
    pub async fn post(
        &self,
        authorization: &str,
        batch: &AccountLimitObservationsBatch,
    ) -> (u16, String) {
        self.post_json(
            authorization,
            &serde_json::to_value(batch).expect("encode the batch"),
        )
        .await
    }

    /// GET an answer route with the hub's own GUI token; the JSON body.
    pub async fn get(&self, path: &str) -> serde_json::Value {
        let response = reqwest::Client::new()
            .get(self.url(path))
            .header(
                reqwest::header::AUTHORIZATION,
                self.harness.gui_authorization(),
            )
            .send()
            .await
            .expect("get an answer");
        assert_eq!(response.status().as_u16(), 200, "GET {path}");
        response.json().await.expect("a JSON answer")
    }

    /// How many rows a table holds (every organization).
    pub async fn count(&self, table: &str) -> i64 {
        use sqlx::Row as _;
        sqlx::query(&format!("SELECT COUNT(*) AS n FROM {table}"))
            .fetch_one(self.db().pool())
            .await
            .unwrap_or_else(|error| panic!("count {table}: {error}"))
            .try_get::<i64, _>("n")
            .expect("n")
    }
}

/// A batch carrying only `bindings`, sent at `sent_at_ms`.
pub fn bindings_batch(
    sent_at_ms: i64,
    bindings: Vec<AccountBindingUpload>,
) -> AccountLimitObservationsBatch {
    AccountLimitObservationsBatch {
        sent_at_ms,
        observations: Vec::new(),
        refreshed: Vec::new(),
        facts: Vec::new(),
        roster: None,
        device_status: None,
        bindings,
    }
}

/// One binding element.
pub fn upload(account_id: &str, reason: &str, decided: bool, at_ms: i64) -> AccountBindingUpload {
    AccountBindingUpload {
        account_id: account_id.to_string(),
        reason: reason.to_string(),
        reset_ordering_decided: decided,
        at_ms,
    }
}
