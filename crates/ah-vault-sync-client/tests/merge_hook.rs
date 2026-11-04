// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plaintext-level merge hook ([`ah_vault_sync_client::ObjectMerger`])
//! driven through the **real** [`VaultSyncClient`] between two devices of one
//! vault (`specs/Vault-Account-Registry.md` § Edits from several devices,
//! decision Q71, applied per object by Q88 of
//! `specs/Vault-Account-Credentials.md`):
//!
//! - a push conflict (`409`) on a merged object is answered with the merged
//!   plaintext, sealed and pushed at the next remote version, once: a second
//!   conflict is an error, never a loop;
//! - a pulled copy the merger refuses (a replayed lower revision) is not
//!   installed and the local copy stays;
//! - a pulled copy answered with `InstallThenSeal` is installed, the merged
//!   successor is sealed over it, and the next push uploads it;
//! - objects the merger does not handle keep the default rule.
//!
//! # Mocks
//!
//! - **Vault relay**: an in-process `axum` blind object store on an ephemeral
//!   port (the pattern of `shared_object_sync.rs`). Justification: the real
//!   relay is in the commercial platform behind Postgres; the assertions read
//!   exactly what it stored.
//! - **Merger**: a small policy over JSON `{rev, items, old?}` documents, so
//!   the client's handling of each decision is tested apart from the account
//!   entries' own merge rules (tested in `ah-credentials` and `ah-cli`).

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_vault::{EnrollmentGrant, Vault, generate_device, new_enrollment_request};
use ah_vault_sync_client::{
    ConflictDecision, ObjectMerger, PullDecision, SyncDirection, VaultSyncClient,
    VaultSyncTransport,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const PASSPHRASE: &str = "merge-hook-passphrase";
const ID: &str = "merge_doc";

// ---------------------------------------------------------------------------
// Relay
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Relay {
    objects: Arc<Mutex<BTreeMap<String, (i64, String)>>>,
}

async fn put_object(
    State(relay): State<Relay>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ciphertext = body["ciphertext"].as_str().unwrap_or_default().to_string();
    let version = body["version"].as_i64().unwrap_or(0);
    let mut objects = relay.objects.lock().expect("lock");
    let next = objects.get(&id).map_or(0, |(version, _)| *version) + 1;
    if version != next {
        return (
            StatusCode::CONFLICT,
            Json(json!({"detail": format!("stale version: expected {next}, got {version}")})),
        )
            .into_response();
    }
    objects.insert(id.clone(), (version, ciphertext));
    Json(json!({"objectId": id, "version": version})).into_response()
}

async fn get_object(State(relay): State<Relay>, Path(id): Path<String>) -> Response {
    match relay.objects.lock().expect("lock").get(&id) {
        Some((version, ciphertext)) => {
            Json(json!({"objectId": id, "version": version, "ciphertext": ciphertext}))
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn list_objects(State(relay): State<Relay>) -> Response {
    let objects: Vec<Value> = relay
        .objects
        .lock()
        .expect("lock")
        .iter()
        .map(|(id, (version, _))| json!({"objectId": id, "version": version}))
        .collect();
    Json(json!({"objects": objects})).into_response()
}

async fn start_relay() -> (String, Relay) {
    let relay = Relay::default();
    let app = Router::new()
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
        .with_state(relay.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (url, relay)
}

impl Relay {
    fn get(&self, id: &str) -> (i64, String) {
        self.objects.lock().expect("lock")[id].clone()
    }

    /// Store `ciphertext` under `id` at the next version (a replay).
    fn replay(&self, id: &str, ciphertext: String) {
        let mut objects = self.objects.lock().expect("lock");
        let version = objects.get(id).map_or(1, |(version, _)| version + 1);
        objects.insert(id.to_string(), (version, ciphertext));
    }

    /// Accept the next put of `id` as if another device had won the race:
    /// bump the stored version without changing the content.
    fn bump(&self, id: &str) {
        let (_, ciphertext) = self.get(id);
        self.replay(id, ciphertext);
    }
}

// ---------------------------------------------------------------------------
// Merger
// ---------------------------------------------------------------------------

/// The union of `items`, `rev` one above both; `{"old": true}` stands for a
/// write of an older release (no `rev`).
struct UnionMerger {
    conflicts: Mutex<usize>,
}

fn doc(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("a test document")
}

fn union(a: &Value, b: &Value) -> Vec<u8> {
    let items: BTreeSet<String> = [a, b]
        .iter()
        .flat_map(|doc| doc["items"].as_array().cloned().unwrap_or_default())
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect();
    let rev = a["rev"].as_u64().unwrap_or(0).max(b["rev"].as_u64().unwrap_or(0)) + 1;
    serde_json::to_vec(&json!({"rev": rev, "items": items})).expect("encode")
}

impl ObjectMerger for UnionMerger {
    fn handles(&self, id: &str) -> bool {
        id.starts_with("merge_")
    }

    fn on_conflict(&self, _id: &str, local: &[u8], remote: &[u8]) -> ConflictDecision {
        *self.conflicts.lock().expect("lock") += 1;
        ConflictDecision::Push(union(&doc(local), &doc(remote)))
    }

    fn on_pull(&self, _id: &str, local: Option<&[u8]>, remote: &[u8]) -> PullDecision {
        let Some(local) = local else {
            return PullDecision::Install;
        };
        let (local, remote) = (doc(local), doc(remote));
        if remote["old"] == true {
            return PullDecision::InstallThenSeal(union(&local, &remote));
        }
        if remote["rev"].as_u64() < local["rev"].as_u64() {
            return PullDecision::Refuse;
        }
        PullDecision::Install
    }
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

struct Device {
    _dir: tempfile::TempDir,
    vault: Vault,
    client: VaultSyncClient,
}

impl Device {
    fn seal(&mut self, value: Value) {
        self.vault
            .seal_personal_with_id(ID, &serde_json::to_vec(&value).expect("encode"))
            .expect("seal");
    }

    fn read(&mut self) -> Value {
        let object = self.vault.read_sealed_object(ID).expect("read").expect("present");
        doc(&self.vault.open_sealed_object(&object).expect("open"))
    }

    async fn sync(&mut self, direction: SyncDirection) -> ah_vault_sync_client::SyncReport {
        self.client.sync_once(&mut self.vault, direction).await.expect("sync")
    }
}

/// Two devices of one vault (the second enrolled by the first), each with a
/// client carrying `merger`.
fn two_devices(url: &str, merger: &Arc<UnionMerger>) -> (Device, Device) {
    let dir_a = tempfile::tempdir().expect("tempdir");
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASSPHRASE, "device-a").expect("first device");
    let dir_b = tempfile::tempdir().expect("tempdir");
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = a
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .expect("approve");
    let grant: EnrollmentGrant =
        serde_json::from_slice(&serde_json::to_vec(&grant).expect("ser")).expect("de");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASSPHRASE).expect("join");
    b.unlock(PASSPHRASE).expect("unlock b");
    let client = |name: &str| {
        VaultSyncClient::new(VaultSyncTransport::from_url(url, name).expect("transport"))
            .with_merger(merger.clone() as Arc<dyn ObjectMerger>)
    };
    (
        Device {
            _dir: dir_a,
            vault: a,
            client: client("bearer-a"),
        },
        Device {
            _dir: dir_b,
            vault: b,
            client: client("bearer-b"),
        },
    )
}

/// A per-test log; its path and size are printed when the test fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-vault-sync-client-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open");
        writeln!(file, "{}", text.as_ref()).expect("append");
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Every decision of the merge hook, through the real client, between two
/// devices of one vault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_client_follows_the_mergers_decisions() {
    let log = TestLog::new("the_client_follows_the_mergers_decisions");
    let (url, relay) = start_relay().await;
    let merger = Arc::new(UnionMerger {
        conflicts: Mutex::new(0),
    });
    let (mut a, mut b) = two_devices(&url, &merger);

    // A writes, B pulls it.
    a.seal(json!({"rev": 1, "items": ["a1"]}));
    a.sync(SyncDirection::Both).await;
    let (_, first_ciphertext) = relay.get(ID);
    b.sync(SyncDirection::Pull).await;
    assert_eq!(b.read()["items"], json!(["a1"]));

    // Concurrent edits: A pushes first, B's push conflicts and is merged.
    a.seal(json!({"rev": 2, "items": ["a1", "a2"]}));
    a.sync(SyncDirection::Push).await;
    b.seal(json!({"rev": 2, "items": ["a1", "b1"]}));
    let report = b.sync(SyncDirection::Push).await;
    log.line(format!("conflict push: {report:?}"));
    assert_eq!(report.merged, vec![ID.to_string()], "{report:?}");
    assert_eq!(report.pushed, vec![ID.to_string()]);
    assert_eq!(*merger.conflicts.lock().unwrap(), 1);
    assert_eq!(relay.get(ID).0, 3, "pushed at the next remote version");
    assert_eq!(b.read(), json!({"rev": 3, "items": ["a1", "a2", "b1"]}));
    a.sync(SyncDirection::Pull).await;
    assert_eq!(a.read(), json!({"rev": 3, "items": ["a1", "a2", "b1"]}));

    // A second conflict on the merged push is an error, never a loop: the
    // relay moves on between B's read and its put.
    b.seal(json!({"rev": 4, "items": ["a1", "a2", "b1", "b2"]}));
    let racing = Arc::new(RaceOnce {
        inner: merger.clone(),
        relay: relay.clone(),
    });
    let racing_client =
        VaultSyncClient::new(VaultSyncTransport::from_url(&url, "bearer-b").expect("transport"))
            .with_merger(racing as Arc<dyn ObjectMerger>);
    relay.bump(ID);
    let outcome = racing_client.sync_once(&mut b.vault, SyncDirection::Push).await;
    log.line(format!("double conflict: {outcome:?}"));
    assert!(
        matches!(
            outcome,
            Err(ah_vault_sync_client::SyncError::Conflict { .. })
        ),
        "{outcome:?}"
    );
    // The next pass converges.
    let report = b.sync(SyncDirection::Push).await;
    assert_eq!(report.pushed, vec![ID.to_string()], "{report:?}");
    a.sync(SyncDirection::Pull).await;
    assert_eq!(a.read()["items"], json!(["a1", "a2", "b1", "b2"]));

    // A replayed older version is refused; the local copy stays.
    let rev_before = b.read()["rev"].clone();
    relay.replay(ID, first_ciphertext);
    let report = b.sync(SyncDirection::Pull).await;
    log.line(format!("replay pull: {report:?}"));
    assert_eq!(report.refused, vec![ID.to_string()], "{report:?}");
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(b.read()["rev"], rev_before, "the local copy stays");

    // An older release's write is installed, merged over, and the merge is
    // uploaded by the next push.
    let old = {
        // A seals it (A does not sync again), and the relay serves it.
        a.seal(json!({"old": true, "items": ["legacy"]}));
        let sealed = a.vault.read_sealed_object(ID).unwrap().unwrap();
        ah_vault_sync_client::objectkind::encode(&ah_vault_sync_client::WireObject::Personal(
            sealed,
        ))
        .expect("encode")
    };
    relay.replay(ID, old);
    let report = b.sync(SyncDirection::Pull).await;
    log.line(format!("old-release pull: {report:?}"));
    assert_eq!(report.merged, vec![ID.to_string()], "{report:?}");
    assert!(report.pulled.contains(&ID.to_string()));
    let merged = b.read();
    assert_eq!(
        merged["items"],
        json!(["a1", "a2", "b1", "b2", "legacy"]),
        "{merged}"
    );
    let before = relay.get(ID).0;
    let report = b.sync(SyncDirection::Push).await;
    assert_eq!(report.pushed, vec![ID.to_string()], "{report:?}");
    assert_eq!(relay.get(ID).0, before + 1, "the merge is uploaded");
}

/// A merger that, the first time it answers a conflict, lets another write
/// land on the relay before the merged put arrives.
struct RaceOnce {
    inner: Arc<UnionMerger>,
    relay: Relay,
}

impl ObjectMerger for RaceOnce {
    fn handles(&self, id: &str) -> bool {
        self.inner.handles(id)
    }

    fn on_conflict(&self, id: &str, local: &[u8], remote: &[u8]) -> ConflictDecision {
        self.relay.bump(id);
        self.inner.on_conflict(id, local, remote)
    }

    fn on_pull(&self, id: &str, local: Option<&[u8]>, remote: &[u8]) -> PullDecision {
        self.inner.on_pull(id, local, remote)
    }
}
