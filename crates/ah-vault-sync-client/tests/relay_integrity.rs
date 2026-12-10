// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relay integrity through the **real** [`VaultSyncClient`]
//! (`specs/Credential-Threat-Model.md` control 8, threat T6): the version a
//! relay acknowledged for an object is a floor of that relay.
//!
//! - A pull the relay answers with an acknowledged object **below** its floor
//!   (listed lower, or listed higher and served lower) refuses that object
//!   with a relay integrity alert ([`SyncReport::relay_integrity`], and
//!   [`SyncError::RelayIntegrity`] for a caller that fails closed), and the
//!   local copy and its ledger entry stay as they were.
//! - A pull the relay answers **without** an acknowledged object (left out of
//!   the listing, or listed and then not found) is refused the same way,
//!   while the objects the relay still holds are pulled as usual.
//! - The push conflict path (what `ah credentials sync` uses) neither papers a
//!   dropped object over with an upload at version 1 nor lets a rolled-back
//!   copy set the next version: both are the same refusal. A put the relay
//!   stores only because it lost the acknowledged version is reported too,
//!   and a put the relay acknowledges at another version than it was asked to
//!   store is not recorded.
//! - Floors are kept per relay vault: a switch to another server starts fresh
//!   floors there, the first server's floors still apply on the way back, and
//!   the acknowledged versions of a vault synced before floors were kept per
//!   relay become floors of the relay it syncs with.
//! - Two overlapping passes of one vault never lower a floor: an answer that
//!   arrives after the other pass recorded a newer version is dropped.
//! - A forward pull is applied as before (the control).
//! - A relay that really lost data is synced again only after the explicit
//!   user action [`VaultSyncClient::accept_relay_loss`].
//!
//! # Mocks
//!
//! - **Vault relay**: an in-process `axum` blind object store on an ephemeral
//!   port, the pattern of `merge_hook.rs` and `shared_object_sync.rs`, with
//!   the platform's write rules (a write presents `stored + 1` and, when it
//!   names one, the stored base). Justification: the real relay lives in the
//!   commercial platform behind Postgres, and these tests must make it lie:
//!   roll an object back, drop it, or serve another version than it lists,
//!   which only a test double can be told to do.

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

const PASSPHRASE: &str = "relay-integrity-passphrase";

// ---------------------------------------------------------------------------
// Relay
// ---------------------------------------------------------------------------

/// A stored copy: (version, ciphertext hex).
type StoredCopy = (i64, String);

/// A held fetch: notified when the fetch arrives, and released by the test.
type Hold = (Arc<Notify>, Arc<Notify>);

#[derive(Clone, Default)]
struct Relay {
    /// Object id -> the copy the relay lists.
    objects: Arc<Mutex<BTreeMap<String, StoredCopy>>>,
    /// What a fetch of an object id answers instead of the stored copy:
    /// `Some(copy)` serves that copy, `None` answers 404.
    served: Arc<Mutex<BTreeMap<String, Option<StoredCopy>>>>,
    /// The version a stored put is acknowledged as, instead of the version it
    /// was stored at (a relay lying about its own write).
    acknowledged_as: Arc<Mutex<Option<i64>>>,
    /// Object id -> the next fetch of it, held: it answers what the relay
    /// held when the fetch arrived, but only once the test releases it (a
    /// slow relay answer).
    holds: Arc<Mutex<BTreeMap<String, Hold>>>,
    /// Every `PUT` received, stored or refused.
    puts: Arc<Mutex<usize>>,
}

async fn put_object(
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

async fn get_object(State(relay): State<Relay>, Path(id): Path<String>) -> Response {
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
    fn get(&self, id: &str) -> Option<StoredCopy> {
        self.objects.lock().expect("lock").get(id).cloned()
    }

    /// Roll the stored copy of `id` back to `version` holding `ciphertext`.
    fn set(&self, id: &str, version: i64, ciphertext: &str) {
        self.objects
            .lock()
            .expect("lock")
            .insert(id.to_string(), (version, ciphertext.to_string()));
    }

    /// Drop `id`, as a relay that deleted or lost it.
    fn remove(&self, id: &str) {
        self.objects.lock().expect("lock").remove(id);
    }

    /// Make a fetch of `id` answer `copy` (`None`: 404), whatever is listed.
    fn serve(&self, id: &str, copy: Option<(i64, &str)>) {
        self.served.lock().expect("lock").insert(
            id.to_string(),
            copy.map(|(version, ciphertext)| (version, ciphertext.to_string())),
        );
    }

    /// Acknowledge every stored put as `version`, whatever it was stored at
    /// (`None`: at the version it was stored at, as an honest relay does).
    fn acknowledge_puts_as(&self, version: Option<i64>) {
        *self.acknowledged_as.lock().expect("lock") = version;
    }

    /// Hold the next fetch of `id` (see [`Relay::holds`]): returns the
    /// notification of its arrival and its release.
    fn hold_next_get(&self, id: &str) -> Hold {
        let hold = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.holds.lock().expect("lock").insert(id.to_string(), hold.clone());
        hold
    }

    fn puts(&self) -> usize {
        *self.puts.lock().expect("lock")
    }
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

struct Device {
    dir: tempfile::TempDir,
    vault: Vault,
    client: VaultSyncClient,
}

/// The id of the object every scenario syncs.
fn object() -> String {
    ah_vault::object_id("work", "claude")
}

/// The id of a second object, left alone by the relay.
fn other_object() -> String {
    ah_vault::object_id("home", "codex")
}

fn client(url: &str) -> VaultSyncClient {
    VaultSyncClient::new(VaultSyncTransport::from_url(url, "bearer").expect("transport"))
}

impl Device {
    fn new(url: &str) -> Self {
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
    fn copy(&self, url: &str) -> Self {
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
    fn second_handle(&self, url: &str) -> (Vault, VaultSyncClient) {
        let mut vault = Vault::open(self.dir.path().join("credentials"));
        vault.unlock(PASSPHRASE).expect("unlock a second handle");
        (vault, client(url))
    }

    /// The floor this device's client holds for `id` at its relay.
    fn floor(&self, id: &str) -> Option<u64> {
        self.client
            .acknowledged_floors(&self.vault)
            .expect("the floors")
            .get(id)
            .copied()
    }

    fn seal(&mut self, id: &str, token: &str) {
        self.vault
            .seal_personal_with_id(id, json!({ "token": token }).to_string().as_bytes())
            .expect("seal");
    }

    async fn sync(&mut self, direction: SyncDirection) -> Result<SyncReport, SyncError> {
        self.client.sync_once(&mut self.vault, direction).await
    }

    /// The local copy of `id`: its token, its ledger version, and the version
    /// the relay acknowledged for it.
    fn local(&mut self, id: &str) -> (String, u64, Option<u64>) {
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

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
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
async fn acknowledged_at_two(url: &str, relay: &Relay) -> (Device, String) {
    let mut device = Device::new(url);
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
fn alerted(outcome: Result<SyncReport, SyncError>) -> SyncReport {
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

fn rollback(acknowledged: u64, presented: i64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Rollback {
        object_id: object(),
        acknowledged,
        presented,
    }
}

fn missing(acknowledged: u64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Missing {
        object_id: object(),
        acknowledged,
    }
}

fn misacknowledged(requested: i64, answered: i64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Misacknowledged {
        object_id: object(),
        requested,
        answered,
    }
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
// Pull
// ---------------------------------------------------------------------------

/// The control: a newer version another host of the vault pushed is pulled
/// and installed, its version becomes the floor, and nothing is alerted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forward_pull_installs_the_newer_version() {
    let log = TestLog::new("a_forward_pull_installs_the_newer_version");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    let mut other_host = device.copy(&url);
    other_host.seal(&object(), "third");
    other_host
        .sync(SyncDirection::Push)
        .await
        .expect("the other host pushes version 3");
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(3));

    let report = device.sync(SyncDirection::Pull).await;
    log.line(format!("forward pull: {report:?}"));
    let report = report.expect("a forward pull is applied");
    assert_eq!(report.pulled, vec![object()], "{report:?}");
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert!(report.ensure_relay_integrity().is_ok());
    assert_eq!(
        device.local(&object()),
        ("third".to_string(), 3, Some(3)),
        "the newer copy is installed and acknowledged"
    );
}

/// A relay that lists an acknowledged object below the version it
/// acknowledged (a rollback) is refused; the local copy stays. A preview of
/// the pass refuses it too, and plans nothing for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_an_object_listed_below_its_acknowledged_version() {
    let log = TestLog::new("a_pull_refuses_an_object_listed_below_its_acknowledged_version");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    relay.set(&object(), 1, &first);

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull over a rollback: {outcome:?}"));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy and its acknowledged version stay"
    );
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert!(
        report.pulled.is_empty() && report.unchanged.is_empty(),
        "a refused object is neither pulled nor in sync: {report:?}"
    );

    let preview = device.client.dry_run(&device.vault, SyncDirection::Both).await;
    log.line(format!("preview over a rollback: {preview:?}"));
    let preview = alerted(preview);
    assert_eq!(preview.relay_integrity, vec![rollback(2, 1)]);
    assert!(
        preview.pushed.is_empty() && preview.pulled.is_empty() && preview.conflicts.is_empty(),
        "the preview plans nothing for a refused object: {preview:?}"
    );
}

/// A relay that lists a newer version but serves an older copy below the
/// acknowledged version is refused before the copy is installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_an_older_copy_served_behind_a_newer_listing() {
    let log = TestLog::new("a_pull_refuses_an_older_copy_served_behind_a_newer_listing");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    let (_, current) = relay.get(&object()).expect("stored");
    relay.set(&object(), 3, &current);
    relay.serve(&object(), Some((1, &first)));

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull of a copy served below the floor: {outcome:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the older copy must not replace the local one"
    );
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert!(report.pulled.is_empty(), "{report:?}");
}

/// A relay that leaves an acknowledged object out of its listing (a
/// deletion) is refused for that object; the local copy stays, and the pass
/// goes on: a newer version of an object the relay still holds is pulled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_a_listing_without_an_acknowledged_object() {
    let log = TestLog::new("a_pull_refuses_a_listing_without_an_acknowledged_object");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    device.seal(&other_object(), "other");
    device.sync(SyncDirection::Push).await.expect("push the other object");
    let mut other_host = device.copy(&url);
    other_host.seal(&other_object(), "other-newer");
    other_host
        .sync(SyncDirection::Push)
        .await
        .expect("the other host pushes the other object at version 2");
    relay.remove(&object());

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull without an acknowledged object: {outcome:?}"));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy and its acknowledged version stay"
    );
    assert_eq!(
        device.local(&other_object()),
        ("other-newer".to_string(), 2, Some(2)),
        "the object the relay still holds is pulled"
    );
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![missing(2)]);
    assert_eq!(report.pulled, vec![other_object()], "{report:?}");
}

/// A relay that lists an acknowledged object and then answers 404 for it is
/// refused the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_an_acknowledged_object_the_relay_no_longer_serves() {
    let log = TestLog::new("a_pull_refuses_an_acknowledged_object_the_relay_no_longer_serves");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    let (_, current) = relay.get(&object()).expect("stored");
    relay.set(&object(), 3, &current);
    relay.serve(&object(), None);

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull of an object answered 404: {outcome:?}"));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy and its acknowledged version stay"
    );
    assert_eq!(alerted(outcome).relay_integrity, vec![missing(2)]);
}

// ---------------------------------------------------------------------------
// Push conflicts (`push_objects`, as `ah credentials sync` drives it)
// ---------------------------------------------------------------------------

/// A local change whose put meets a relay that dropped the acknowledged
/// object is refused, not uploaded afresh at version 1 (which would also
/// lower the floor to 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_conflict_refuses_a_relay_that_dropped_the_object() {
    let log = TestLog::new("a_push_conflict_refuses_a_relay_that_dropped_the_object");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    device.seal(&object(), "local-change");
    relay.remove(&object());

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!(
        "push over a dropped object: {outcome:?} {report:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("local-change".to_string(), 3, Some(2)),
        "the local change and the acknowledged version stay"
    );
    assert_eq!(
        relay.get(&object()),
        None,
        "nothing was uploaded over the alert"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![missing(2)]);
    assert!(report.pushed.is_empty(), "{report:?}");
}

/// A local change whose put meets a relay rolled back below the acknowledged
/// version is refused: the rolled-back copy neither wins the conflict nor
/// sets the version of the next put.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_conflict_refuses_a_copy_below_the_acknowledged_version() {
    let log = TestLog::new("a_push_conflict_refuses_a_copy_below_the_acknowledged_version");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    device.seal(&object(), "local-change");
    relay.set(&object(), 1, &first);

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!("push over a rollback: {outcome:?} {report:?}"));
    assert_eq!(
        device.local(&object()),
        ("local-change".to_string(), 3, Some(2)),
        "the local change and the acknowledged version stay"
    );
    assert_eq!(
        relay.get(&object()),
        Some((1, first)),
        "nothing was uploaded over the alert"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert!(report.pushed.is_empty(), "{report:?}");
}

/// An unchanged object put again (`ah credentials sync` puts every object of
/// the ledger) to a relay that dropped it is stored: the relay no longer holds
/// the version that would refuse the put as stale. The put restores the copy,
/// and the loss is still an alert instead of passing unnoticed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_the_relay_stores_over_a_dropped_object_still_alerts() {
    let log = TestLog::new("a_put_the_relay_stores_over_a_dropped_object_still_alerts");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "only");
    device.sync(SyncDirection::Push).await.expect("push version 1");
    assert_eq!(device.local(&object()), ("only".to_string(), 1, Some(1)));
    relay.remove(&object());

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!("put over a dropped object: {outcome:?} {report:?}"));
    assert_eq!(
        device.local(&object()),
        ("only".to_string(), 1, Some(1)),
        "the acknowledged version stays"
    );
    assert_eq!(
        relay.get(&object()).map(|(version, _)| version),
        Some(1),
        "the put restored the copy"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![missing(1)]);
    assert_eq!(report.pushed, vec![object()], "{report:?}");
}

/// The same for a relay rolled back by exactly one version: the put of the
/// unchanged copy is stored over the older one, and the rollback is still an
/// alert.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_the_relay_stores_over_a_rolled_back_object_still_alerts() {
    let log = TestLog::new("a_put_the_relay_stores_over_a_rolled_back_object_still_alerts");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    relay.set(&object(), 1, &first);

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!(
        "put over a rolled-back object: {outcome:?} {report:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the acknowledged version stays"
    );
    assert_eq!(
        relay.get(&object()).map(|(version, _)| version),
        Some(2),
        "the put restored the copy"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
}

/// A put the relay acknowledges at another version than the one it was asked
/// to store (a relay lying about its own write) is not recorded: a higher
/// version would become a floor the relay never stored, and a lower one would
/// hide a rollback. The contradiction is an alert, the local change stays
/// unsynced, and once the relay acknowledges honestly the next pass records
/// the version it stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_acknowledged_at_another_version_is_not_recorded() {
    let log = TestLog::new("a_put_acknowledged_at_another_version_is_not_recorded");
    for answered in [7, 1] {
        let (url, relay) = start_relay().await;
        let (mut device, _) = acknowledged_at_two(&url, &relay).await;
        device.seal(&object(), "local-change");
        relay.acknowledge_puts_as(Some(answered));

        let mut report = SyncReport::default();
        let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
        log.line(format!(
            "put acknowledged as {answered}: {outcome:?} {report:?}"
        ));
        assert_eq!(
            device.local(&object()),
            ("local-change".to_string(), 3, Some(2)),
            "the version the relay claims ({answered}) is not recorded"
        );
        assert_eq!(
            device.floor(&object()),
            Some(2),
            "nor does it move the floor ({answered})"
        );
        let report = alerted(outcome.map(|()| report));
        assert_eq!(report.relay_integrity, vec![misacknowledged(3, answered)]);
        assert!(report.pushed.is_empty(), "{report:?}");

        relay.acknowledge_puts_as(None);
        let honest = device.sync(SyncDirection::Both).await;
        log.line(format!("pass with honest acknowledgements: {honest:?}"));
        let honest = honest.expect("a pass with honest acknowledgements");
        assert!(honest.relay_integrity.is_empty(), "{honest:?}");
        assert_eq!(
            device.local(&object()),
            ("local-change".to_string(), 3, Some(3)),
            "the version the relay stored is recorded ({answered})"
        );
        assert_eq!(device.floor(&object()), Some(3));
    }
}

// ---------------------------------------------------------------------------
// Floors per relay
// ---------------------------------------------------------------------------

/// Floors belong to the relay vault that acknowledged them. A switch to
/// another server starts fresh floors there: the new server holds none of the
/// objects the first one acknowledged, which is no relay loss, and the vault
/// syncs with it as usual. Back on the first server, its floors still apply:
/// a rollback there is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_switch_starts_fresh_floors_and_the_first_servers_still_apply() {
    let log = TestLog::new("a_server_switch_starts_fresh_floors_and_the_first_servers_still_apply");
    let (url_a, relay_a) = start_relay().await;
    let (url_b, relay_b) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url_a, &relay_a).await;

    device.client = client(&url_b);
    let switched = device.sync(SyncDirection::Both).await;
    log.line(format!("pass against the new server: {switched:?}"));
    let switched = switched.expect("a pass against a new server");
    assert!(
        switched.relay_integrity.is_empty(),
        "a new server is not a relay that lost the vault's objects: {switched:?}"
    );
    assert!(
        relay_b.get(&object()).is_some(),
        "the vault's object is pushed to the new server"
    );

    device.client = client(&url_a);
    let back = device.sync(SyncDirection::Both).await;
    log.line(format!("pass back on the first server: {back:?}"));
    let back = back.expect("a pass back on the first server");
    assert!(back.relay_integrity.is_empty(), "{back:?}");
    assert_eq!(device.floor(&object()), Some(2));

    relay_a.set(&object(), 1, &first);
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull over a rollback on the first server: {outcome:?}"
    ));
    assert_eq!(
        alerted(outcome).relay_integrity,
        vec![rollback(2, 1)],
        "the first server's floors still apply"
    );
}

/// A vault synced before floors were kept per relay holds its acknowledged
/// versions only in the ledger. Its next pass makes them floors of the relay
/// it syncs with, so a rollback there is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_versions_in_the_ledger_become_floors_of_the_current_relay() {
    let log =
        TestLog::new("acknowledged_versions_in_the_ledger_become_floors_of_the_current_relay");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    let store = device.vault.paths().vault_dir().join(ah_vault_sync_client::floors::FLOORS_FILE);
    assert!(
        store.is_file(),
        "the passes so far kept their floors in the store"
    );
    std::fs::remove_file(&store).expect("remove the store, as before floors were kept per relay");

    relay.set(&object(), 1, &first);
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull over a rollback, floors from the ledger: {outcome:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy stays"
    );
    assert_eq!(
        alerted(outcome).relay_integrity,
        vec![rollback(2, 1)],
        "the ledger's acknowledged version is a floor of the current relay"
    );
    assert!(store.is_file(), "the store is created from the ledger");
}

// ---------------------------------------------------------------------------
// Overlapping passes of one vault
// ---------------------------------------------------------------------------

/// Two passes of one vault overlap (the daemon and `ah credentials sync`). The
/// relay answers one pass's fetch late, after the other pass installed and
/// recorded a newer version of the object: the late, older copy must neither
/// replace the local copy nor lower the floor. Neither is it an alert: the
/// relay served it before it acknowledged the newer version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_answer_to_an_overlapping_pass_never_lowers_the_floor() {
    let log = TestLog::new("a_late_answer_to_an_overlapping_pass_never_lowers_the_floor");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "first");
    device.sync(SyncDirection::Push).await.expect("push version 1");
    let mut other_host = device.copy(&url);
    other_host.seal(&object(), "second");
    other_host
        .sync(SyncDirection::Push)
        .await
        .expect("the other host pushes version 2");

    // The first pass fetches version 2, and the relay answers it only once
    // the overlapping pass has installed version 3.
    let (arrived, release) = relay.hold_next_get(&object());
    let (mut second_vault, second_client) = device.second_handle(&url);
    let late_pass = device.client.sync_once(&mut device.vault, SyncDirection::Pull);
    let overlapping_pass = async {
        arrived.notified().await;
        other_host.seal(&object(), "third");
        other_host
            .sync(SyncDirection::Push)
            .await
            .expect("the other host pushes version 3");
        let report = second_client.sync_once(&mut second_vault, SyncDirection::Pull).await;
        release.notify_one();
        report
    };
    let (late, overlapping) = tokio::join!(late_pass, overlapping_pass);
    log.line(format!("overlapping pass: {overlapping:?}"));
    log.line(format!("late pass: {late:?}"));
    let overlapping = overlapping.expect("the overlapping pass");
    assert_eq!(overlapping.pulled, vec![object()], "{overlapping:?}");
    let late = late.expect("the late pass");
    assert!(late.relay_integrity.is_empty(), "{late:?}");
    assert!(
        late.pulled.is_empty(),
        "the late copy is not installed: {late:?}"
    );

    assert_eq!(
        device.local(&object()),
        ("third".to_string(), 3, Some(3)),
        "the newer copy and its acknowledged version stay"
    );
    assert_eq!(
        device.floor(&object()),
        Some(3),
        "the floor stays at the newer acknowledgement"
    );
}

// ---------------------------------------------------------------------------
// The explicit user action
// ---------------------------------------------------------------------------

/// A relay that really lost an object (reset or replaced) stays an alert,
/// with nothing uploaded, until the user accepts the loss; then the next pass
/// uploads the local copy again, its new version is the floor, and the pass
/// after that is quiet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_relay_loss_is_uploaded_again() {
    let log = TestLog::new("an_accepted_relay_loss_is_uploaded_again");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    relay.remove(&object());
    let puts = relay.puts();

    let refused = device.sync(SyncDirection::Both).await;
    log.line(format!("pass over the lost object: {refused:?}"));
    assert_eq!(alerted(refused).relay_integrity, vec![missing(2)]);
    assert_eq!(relay.puts(), puts, "no put over the alert");
    let again = device.sync(SyncDirection::Both).await;
    assert_eq!(
        alerted(again).relay_integrity,
        vec![missing(2)],
        "the alert stays until accepted"
    );
    assert_eq!(relay.puts(), puts, "still no put over the alert");

    let accepted = device
        .client
        .accept_relay_loss(&device.vault, &[object(), other_object()])
        .expect("accept");
    assert_eq!(
        accepted,
        vec![object()],
        "only an acknowledged object has a floor to drop"
    );
    let report = device.sync(SyncDirection::Both).await;
    log.line(format!("pass after the accepted loss: {report:?}"));
    let report = report.expect("the accepted loss is synced");
    assert!(report.pushed.contains(&object()), "{report:?}");
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(1));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 1, Some(1)),
        "the relay's new version is the floor"
    );
    let puts = relay.puts();
    let quiet = device.sync(SyncDirection::Both).await.expect("a quiet pass");
    assert!(quiet.relay_integrity.is_empty(), "{quiet:?}");
    assert_eq!(relay.puts(), puts, "and then left alone");
}

/// A relay restored from an older copy is reconciled once the user accepts
/// it: the fresher local copy is pushed over it at the relay's next version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_rollback_is_reconciled() {
    let log = TestLog::new("an_accepted_rollback_is_reconciled");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    relay.set(&object(), 1, &first);
    let puts = relay.puts();

    let refused = device.sync(SyncDirection::Both).await;
    log.line(format!("pass over the rollback: {refused:?}"));
    assert_eq!(alerted(refused).relay_integrity, vec![rollback(2, 1)]);
    assert_eq!(relay.puts(), puts, "no put over the alert");

    device.client.accept_relay_loss(&device.vault, &[object()]).expect("accept");
    let report = device.sync(SyncDirection::Both).await;
    log.line(format!("pass after the accepted rollback: {report:?}"));
    let report = report.expect("the accepted rollback is reconciled");
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(2));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy won and is acknowledged again"
    );
}
