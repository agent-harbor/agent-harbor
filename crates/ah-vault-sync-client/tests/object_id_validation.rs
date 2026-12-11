// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Access-control regression tests for object-id authority at the sync boundary.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics only on failure.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_vault::SealedObject;
use ah_vault_sync_client::{
    SyncDirection, SyncError, VaultSyncClient, VaultSyncTransport, WireObject, objectkind,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{net::TcpListener, task::JoinHandle};

const PASS: &str = "victim-vault-passphrase";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-vault-sync-client-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={name}").expect("write test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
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

#[derive(Clone, Default)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

#[derive(Clone, Default)]
struct MockState {
    objects: Arc<Mutex<BTreeMap<String, StoredObject>>>,
}

struct MockServer {
    base_url: String,
    state: MockState,
    handle: JoinHandle<()>,
}

impl MockServer {
    fn insert(&self, object_id: &str, ciphertext: String, version: i64) {
        self.state.objects.lock().expect("lock").insert(
            object_id.to_string(),
            StoredObject {
                version,
                ciphertext,
            },
        );
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_mock() -> MockServer {
    let state = MockState::default();
    let app = Router::new()
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", get(get_object))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock");
    });
    MockServer {
        base_url,
        state,
        handle,
    }
}

fn bearer_rejection(headers: &HeaderMap) -> Option<Response> {
    let ok = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("Bearer "))
        .unwrap_or(false);
    if ok {
        None
    } else {
        Some((StatusCode::UNAUTHORIZED, "missing bearer").into_response())
    }
}

async fn get_object(
    State(state): State<MockState>,
    Path(object_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let objects = state.objects.lock().expect("lock");
    match objects.get(&object_id) {
        Some(o) => (
            StatusCode::OK,
            Json(json!({
                "objectId": object_id,
                "version": o.version,
                "ciphertext": o.ciphertext,
            })),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn list_objects(State(state): State<MockState>, headers: HeaderMap) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let objects = state.objects.lock().expect("lock");
    let list: Vec<Value> = objects
        .iter()
        .map(|(id, o)| json!({ "objectId": id, "version": o.version }))
        .collect();
    (StatusCode::OK, Json(json!({ "objects": list }))).into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malicious_pull_rejects_object_id_confusion_without_overwriting_umk() {
    let mut log =
        TestLog::new("malicious_pull_rejects_object_id_confusion_without_overwriting_umk");
    let mock = start_mock().await;

    let dir = tempdir().expect("tempdir");
    let creds = dir.path().join("credentials");
    let mut vault = ah_vault::Vault::open(&creds);
    vault.create(PASS).expect("create victim vault");
    vault.unlock(PASS).expect("unlock victim vault");

    let original_umk = std::fs::read(vault.paths().umk_file()).expect("read original umk");
    log.line(format!("original_umk_len={}", original_umk.len()));

    let listed_id = "acct_work_codex";
    let malicious = SealedObject {
        version: 1,
        id: "../umk".to_string(),
        bound_version: None,
        wrapped_dek: vec![1, 2, 3, 4],
        sealed_secret: vec![5, 6, 7, 8],
    };
    let ciphertext =
        objectkind::encode(&WireObject::Personal(malicious)).expect("encode malicious wire object");
    mock.insert(listed_id, ciphertext, 1);
    log.line(format!("mock_listed_id={listed_id}"));

    let client = VaultSyncClient::new(
        VaultSyncTransport::from_url(&mock.base_url, "attacker-controlled-relay")
            .expect("transport"),
    );
    let result = client.sync_once(&mut vault, SyncDirection::Pull).await;
    log.line(format!("pull_result={result:?}"));

    let after_umk = std::fs::read(vault.paths().umk_file()).expect("read post-pull umk");
    log.line(format!("after_umk_len={}", after_umk.len()));

    assert_eq!(
        after_umk, original_umk,
        "a remote object body must not be able to choose ../umk.json as its install path"
    );
    assert!(
        matches!(&result, Err(SyncError::Malformed(message)) if message.contains("object id")),
        "expected an object-id validation error, got {result:?}"
    );

    mock.stop().await;
}
