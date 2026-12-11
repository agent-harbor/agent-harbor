// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mock vault relay and the devices the relay integrity tests
//! (`relay_integrity.rs`, `relay_configuration.rs`) sync with it.
//!
//! The relay is an in-process `axum` blind object store on an ephemeral port,
//! the pattern of `merge_hook.rs` and `shared_object_sync.rs`, with the
//! platform's write rules (a write presents `stored + 1` and, when it names
//! one, the stored base). Justification: the real relay lives in the
//! commercial platform behind Postgres, and these tests must make it lie:
//! roll an object back, drop it, serve another version than it lists, or
//! answer late, which only a test double can be told to do.

// Each test binary that includes this module uses its own subset of it.
#![allow(dead_code)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_vault::Vault;
use ah_vault_sync_client::{
    RelayIntegrityViolation, SyncDirection, SyncError, SyncReport, VaultSyncClient,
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
use tokio::sync::Notify;

pub const PASSPHRASE: &str = "relay-integrity-passphrase";

// Unsigned platform session tokens: header {"alg":"HS256","typ":"JWT"}, the
// claims named, and a placeholder signature. The client reads their claims
// without verifying them, as it reads the relay's real tokens.
/// `sub` user-1, `tenant_id` org-a.
pub const ORG_A_USER_1: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJ0ZW5hbnRfaWQiOiJvcmctYSIsImV4cCI6MX0.c2lnbmF0dXJl";
/// The same identity, renewed (another `exp`, an `iat`).
pub const ORG_A_USER_1_RENEWED: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJ0ZW5hbnRfaWQiOiJvcmctYSIsImV4cCI6MiwiaWF0IjoxfQ.c2lnbmF0dXJl";
/// `sub` user-1, `tenant_id` org-b: renewed for another org.
pub const ORG_B_USER_1: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTEiLCJ0ZW5hbnRfaWQiOiJvcmctYiIsImV4cCI6M30.c2lnbmF0dXJl";
/// `sub` user-2, `tenant_id` org-a: renewed for another user.
pub const ORG_A_USER_2: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1c2VyLTIiLCJ0ZW5hbnRfaWQiOiJvcmctYSIsImV4cCI6M30.c2lnbmF0dXJl";

// ---------------------------------------------------------------------------
// Relay
// ---------------------------------------------------------------------------

/// A stored copy: (version, ciphertext hex).
pub type StoredCopy = (i64, String);

/// A held fetch: notified when the fetch arrives, and released by the test.
pub type Hold = (Arc<Notify>, Arc<Notify>);

#[derive(Clone, Default)]
pub struct Relay {
    /// Object id -> the copy the relay lists.
    pub objects: Arc<Mutex<BTreeMap<String, StoredCopy>>>,
    /// What a fetch of an object id answers instead of the stored copy:
    /// `Some(copy)` serves that copy, `None` answers 404.
    pub served: Arc<Mutex<BTreeMap<String, Option<StoredCopy>>>>,
    /// The version a stored put is acknowledged as, instead of the version it
    /// was stored at (a relay lying about its own write).
    pub acknowledged_as: Arc<Mutex<Option<i64>>>,
    /// Object id -> the next fetch of it, held: it answers what the relay
    /// held when the fetch arrived, but only once the test releases it (a
    /// slow relay answer).
    pub holds: Arc<Mutex<BTreeMap<String, Hold>>>,
    /// Every `PUT` received, stored or refused.
    pub puts: Arc<Mutex<usize>>,
    /// Fields the listing answers with beside `objects` (a relay that reports
    /// itself reset, or as another vault).
    pub listing_extra: Arc<Mutex<serde_json::Map<String, Value>>>,
}

pub async fn put_object(
    State(relay): State<Relay>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    *relay.puts.lock().expect("lock") += 1;
    let ciphertext = body["ciphertext"].as_str().unwrap_or_default().to_string();
    let version = body["version"].as_i64().unwrap_or(0);
    let base = body["baseVersion"].as_i64();
    let mut objects = relay.objects.lock().expect("lock");
    let stored = objects.get(&id).map_or(0, |(version, _)| *version);
    if version != stored + 1 || base.is_some_and(|base| base != stored) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"detail": format!("stale version: stored {stored}, got {version}")})),
        )
            .into_response();
    }
    objects.insert(id.clone(), (version, ciphertext));
    let acknowledged = relay.acknowledged_as.lock().expect("lock").unwrap_or(version);
    Json(json!({"objectId": id, "version": acknowledged})).into_response()
}

pub async fn get_object(State(relay): State<Relay>, Path(id): Path<String>) -> Response {
    let served = relay.served.lock().expect("lock").get(&id).cloned();
    let copy = match served {
        Some(copy) => copy,
        None => relay.objects.lock().expect("lock").get(&id).cloned(),
    };
    let hold = relay.holds.lock().expect("lock").remove(&id);
    if let Some((arrived, release)) = hold {
        arrived.notify_one();
        release.notified().await;
    }
    match copy {
        Some((version, ciphertext)) => {
            Json(json!({"objectId": id, "version": version, "ciphertext": ciphertext}))
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

pub async fn list_objects(State(relay): State<Relay>) -> Response {
    let objects: Vec<Value> = relay
        .objects
        .lock()
        .expect("lock")
        .iter()
        .map(|(id, (version, _))| json!({"objectId": id, "version": version}))
        .collect();
    let mut listing = relay.listing_extra.lock().expect("lock").clone();
    listing.insert("objects".to_string(), Value::Array(objects));
    Json(Value::Object(listing)).into_response()
}

pub async fn start_relay() -> (String, Relay) {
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
    pub fn get(&self, id: &str) -> Option<StoredCopy> {
        self.objects.lock().expect("lock").get(id).cloned()
    }

    /// Roll the stored copy of `id` back to `version` holding `ciphertext`.
    pub fn set(&self, id: &str, version: i64, ciphertext: &str) {
        self.objects
            .lock()
            .expect("lock")
            .insert(id.to_string(), (version, ciphertext.to_string()));
    }

    /// Drop `id`, as a relay that deleted or lost it.
    pub fn remove(&self, id: &str) {
        self.objects.lock().expect("lock").remove(id);
    }

    /// Make a fetch of `id` answer `copy` (`None`: 404), whatever is listed.
    pub fn serve(&self, id: &str, copy: Option<(i64, &str)>) {
        self.served.lock().expect("lock").insert(
            id.to_string(),
            copy.map(|(version, ciphertext)| (version, ciphertext.to_string())),
        );
    }

    /// Acknowledge every stored put as `version`, whatever it was stored at
    /// (`None`: at the version it was stored at, as an honest relay does).
    pub fn acknowledge_puts_as(&self, version: Option<i64>) {
        *self.acknowledged_as.lock().expect("lock") = version;
    }

    /// Hold the next fetch of `id` (see [`Relay::holds`]): returns the
    /// notification of its arrival and its release.
    pub fn hold_next_get(&self, id: &str) -> Hold {
        let hold = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.holds.lock().expect("lock").insert(id.to_string(), hold.clone());
        hold
    }

    /// Answer every listing with `fields` beside its objects.
    pub fn report_in_listing(&self, fields: Value) {
        let Value::Object(fields) = fields else {
            panic!("listing fields are an object");
        };
        *self.listing_extra.lock().expect("lock") = fields;
    }

    pub fn puts(&self) -> usize {
        *self.puts.lock().expect("lock")
    }
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

pub struct Device {
    pub dir: tempfile::TempDir,
    pub vault: Vault,
    pub client: VaultSyncClient,
}

/// The id of the object every scenario syncs.
pub fn object() -> String {
    ah_vault::object_id("work", "claude")
}

/// The id of a second object, left alone by the relay.
pub fn other_object() -> String {
    ah_vault::object_id("home", "codex")
}

pub fn client(url: &str) -> VaultSyncClient {
    client_with_token(url, "bearer")
}

/// A client of the relay at `url` presenting the bearer `token`.
pub fn client_with_token(url: &str, token: &str) -> VaultSyncClient {
    VaultSyncClient::new(VaultSyncTransport::from_url(url, token).expect("transport"))
}

impl Device {
    pub fn new(url: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create(PASSPHRASE).expect("create vault");
        vault.unlock(PASSPHRASE).expect("unlock vault");
        Self {
            dir,
            vault,
            client: client(url),
        }
    }

    /// A second host of the same vault: a copy of this one's directory.
    pub fn copy(&self, url: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        copy_dir(
            &self.dir.path().join("credentials"),
            &dir.path().join("credentials"),
        );
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.unlock(PASSPHRASE).expect("unlock the copy");
        Self {
            dir,
            vault,
            client: client(url),
        }
    }

    /// A second handle on this device's vault with its own client: another
    /// pass of the same vault, as the daemon and `ah credentials sync` are.
    pub fn second_handle(&self, url: &str) -> (Vault, VaultSyncClient) {
        let mut vault = Vault::open(self.dir.path().join("credentials"));
        vault.unlock(PASSPHRASE).expect("unlock a second handle");
        (vault, client(url))
    }

    /// The floor this device's client holds for `id` at its relay.
    pub fn floor(&self, id: &str) -> Option<u64> {
        self.client
            .acknowledged_floors(&self.vault)
            .expect("the floors")
            .get(id)
            .copied()
    }

    /// Seal `id` with a token refreshed at `last_refresh` (RFC 3339), which
    /// the conflict resolution's freshness rules read.
    pub fn seal_refreshed(&mut self, id: &str, token: &str, last_refresh: &str) {
        self.vault
            .seal_personal_with_id(
                id,
                json!({ "token": token, "last_refresh": last_refresh }).to_string().as_bytes(),
            )
            .expect("seal");
    }

    pub fn seal(&mut self, id: &str, token: &str) {
        self.vault
            .seal_personal_with_id(id, json!({ "token": token }).to_string().as_bytes())
            .expect("seal");
    }

    pub async fn sync(&mut self, direction: SyncDirection) -> Result<SyncReport, SyncError> {
        self.client.sync_once(&mut self.vault, direction).await
    }

    /// The local copy of `id`: its token, its ledger version, and the version
    /// the relay acknowledged for it.
    pub fn local(&mut self, id: &str) -> (String, u64, Option<u64>) {
        let plaintext = self.vault.open_object(id).expect("open the local copy");
        let token = serde_json::from_slice::<Value>(&plaintext).expect("a test document")["token"]
            .as_str()
            .expect("a token")
            .to_string();
        let ledger = self.vault.read_sync_state().expect("ledger");
        let entry = ledger.get(id).expect("a ledger entry");
        (token, entry.version, entry.synced_version)
    }
}

pub fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

/// A device whose object the relay acknowledged at version 2 (token
/// `second`), and the ciphertext the relay held at version 1 (token `first`),
/// which a lying relay can serve again.
pub async fn acknowledged_at_two(url: &str, relay: &Relay) -> (Device, String) {
    acknowledged_at_two_as(url, relay, "bearer").await
}

/// [`acknowledged_at_two`], the device's client presenting `token`.
pub async fn acknowledged_at_two_as(url: &str, relay: &Relay, token: &str) -> (Device, String) {
    let mut device = Device::new(url);
    device.client = client_with_token(url, token);
    device.seal(&object(), "first");
    device.sync(SyncDirection::Push).await.expect("push version 1");
    let (_, first) = relay.get(&object()).expect("stored at version 1");
    device.seal(&object(), "second");
    device.sync(SyncDirection::Push).await.expect("push version 2");
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(2));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the relay acknowledged version 2"
    );
    (device, first)
}

/// The report of a pass the relay contradicted, which must have refused the
/// contradicted objects with relay integrity alerts and gone on: the alerts
/// are in [`SyncReport::relay_integrity`], and a caller that fails closed gets
/// the same ones as [`SyncError::RelayIntegrity`]. A test failure when the
/// relay's answer was accepted silently (no alert), or the pass failed.
pub fn alerted(outcome: Result<SyncReport, SyncError>) -> SyncReport {
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            panic!("the pass failed instead of refusing the contradicted object: {error}")
        }
    };
    assert!(
        !report.relay_integrity.is_empty(),
        "the relay contradicted an acknowledged version, and the client did not refuse it with \
         a relay integrity alert: {report:?}"
    );
    match report.ensure_relay_integrity() {
        Err(SyncError::RelayIntegrity { violations }) => {
            assert_eq!(violations, report.relay_integrity, "fail-closed alerts");
        }
        other => panic!("a report with alerts must fail closed on request: {other:?}"),
    }
    report
}

/// The text of the error a refused pass failed with. A test failure when the
/// pass was not refused.
pub fn refused(outcome: Result<SyncReport, SyncError>) -> String {
    match outcome {
        Ok(report) => panic!("the pass was not refused: {report:?}"),
        Err(error) => error.to_string(),
    }
}

pub fn rollback(acknowledged: u64, presented: i64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Rollback {
        object_id: object(),
        acknowledged,
        presented,
    }
}

pub fn missing(acknowledged: u64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Missing {
        object_id: object(),
        acknowledged,
    }
}

pub fn misacknowledged(requested: i64, answered: i64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Misacknowledged {
        object_id: object(),
        requested,
        answered,
    }
}

/// A per-test log; its path and size are printed when the test fails.
pub struct TestLog {
    pub path: PathBuf,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-vault-sync-client-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    pub fn line(&self, text: impl AsRef<str>) {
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
