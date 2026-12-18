// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! G1 f1: the start's reconciliation hands the sessions it left running to
//! the upstream (`apply_startup_reconciliation`), so they are owed to the
//! servers before any recorder registers again, while the sessions it
//! interrupted are handled as before (G7).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{DaemonDiffAnswer, DirectSessionRegistration, SessionStatus};
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, outbox_path,
};
use ah_server::recorder::RecordingAggregator;
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};

use super::{StartupSessionReconciliation, apply_startup_reconciliation};

struct RunningSessions;

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for RunningSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration::bare(SessionStatus::Running))
    }
    async fn diff(&self, _session_id: &str) -> DaemonDiffAnswer {
        not_found()
    }
    async fn logs(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn files(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_metadata(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_content(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_diff(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        Err("no terminal".to_string())
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

/// A pool naming one server, `hub`, that nothing answers: owing a session
/// writes its outbox whether or not the server is reachable.
fn pool_with_unreachable_hub() -> ServerConnectionPool {
    let pool = ServerConnectionPool::new(
        ServerPoolConfig {
            probe_interval: Duration::from_secs(60),
            ..ServerPoolConfig::default()
        },
        Arc::new(CatalogOnlyResolver),
    );
    let catalog: BTreeMap<String, ServerEntry> = [(
        "hub".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: "http://127.0.0.1:9".to_string(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        },
    )]
    .into_iter()
    .collect();
    pool.reconcile(&catalog);
    pool
}

#[tokio::test]
async fn the_sessions_the_start_left_running_are_owed_to_the_servers() {
    let tmp = tempfile::tempdir().unwrap();
    let recordings = tmp.path().to_path_buf();
    let pool = pool_with_unreachable_hub();
    let upstream = DirectUpstream::start(
        pool.clone(),
        recordings.clone(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        DirectUpstreamConfig {
            reverse_stream: false,
            ..DirectUpstreamConfig::default()
        },
    );
    let aggregator = RecordingAggregator::new(recordings.clone());
    let sessions = StartupSessionReconciliation {
        left_running: vec!["left-a".to_string(), "left-b".to_string()],
        interrupted: Vec::new(),
        deferred: Vec::new(),
        replica_owned: None,
    };

    apply_startup_reconciliation(&sessions, Some(&aggregator), Some(&upstream)).await;

    for session_id in &sessions.left_running {
        assert!(
            outbox_path(&recordings, session_id, "hub").exists(),
            "the reconciliation left {session_id} running, and it is not owed to the hub"
        );
    }
    upstream.shutdown();
    pool.shutdown();
}

#[tokio::test]
async fn without_an_upstream_the_start_owes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let aggregator = RecordingAggregator::new(tmp.path().to_path_buf());
    let sessions = StartupSessionReconciliation {
        left_running: vec!["left-a".to_string()],
        interrupted: Vec::new(),
        deferred: Vec::new(),
        replica_owned: None,
    };
    apply_startup_reconciliation(&sessions, Some(&aggregator), None).await;
    assert!(!outbox_path(tmp.path(), "left-a", "hub").exists());
}
