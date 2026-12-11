// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end proof that a team-shared [`ah_vault::SharedObject`] round-trips
//! through the **real** [`ah_vault_sync_client::VaultSyncClient`] — push →
//! platform (mock) → pull — with M7 authorized-refresher provenance intact, and
//! that a provenance-tampered shared object is rejected on pull.
//!
//! This closes the M7 follow-up: the M7 e2e used a direct blind-relay PUT/GET as
//! a stand-in, but the production sync client previously transported only
//! personal `SealedObject`s. Here the production client transports the shared
//! object through the same opaque-ciphertext object endpoints the platform
//! ships (Pass A), reconstructs it as a `SharedObject` on pull via the tagged
//! wire envelope, and the pulling **member** verifies provenance + decrypts
//! byte-identical plaintext.
//!
//! The mock platform store is an in-process `axum` server bound to an ephemeral
//! port — the same pattern as the M4 CLI e2e (`vault_sync_e2e.rs`) and
//! `login_device_flow.rs` — and is a pure blind relay (opaque ciphertext, no
//! object-internals parsing), confirming the server needs no shared-object
//! awareness.
//!
//! The tests after it count the relay's `PUT`s: a sync pass pushes only what
//! the platform does not hold as it is here (OBS-M16, 2026-12-01).

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{net::TcpListener, task::JoinHandle};

use ah_vault_sync_client::{SyncDirection, SyncError, VaultSyncClient, VaultSyncTransport};

const PASS_A: &str = "refresher-vault-passphrase";
const PASS_B: &str = "member-vault-passphrase";

// =============================================================================
// In-process mock platform vault object store (blind relay — opaque ciphertext)
// =============================================================================

#[derive(Clone, Default)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

#[derive(Clone, Default)]
struct MockState {
    objects: Arc<Mutex<BTreeMap<String, StoredObject>>>,
    /// Every `PUT` received, stored or refused.
    puts: Arc<std::sync::atomic::AtomicUsize>,
}

struct MockServer {
    base_url: String,
    state: MockState,
    handle: JoinHandle<()>,
}

impl MockServer {
    /// The `PUT`s the relay received so far.
    fn puts(&self) -> usize {
        self.state.puts.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }

    /// Overwrite a stored object's ciphertext + version verbatim, simulating a
    /// malicious/buggy relay that returns a tampered (but structurally valid)
    /// opaque payload. The server never parses internals — this is the test
    /// injecting bytes the member's M7 provenance gate must then reject on pull.
    fn replace_ciphertext(&self, object_id: &str, ciphertext: String, version: i64) {
        let mut objects = self.state.objects.lock().expect("lock");
        objects.insert(
            object_id.to_string(),
            StoredObject {
                version,
                ciphertext,
            },
        );
    }
}

async fn start_mock() -> MockServer {
    let state = MockState::default();
    let app = Router::new()
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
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

async fn put_object(
    State(state): State<MockState>,
    Path(object_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    state.puts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let ciphertext = body.get("ciphertext").and_then(Value::as_str).unwrap_or_default().to_string();
    let version = body.get("version").and_then(Value::as_i64).unwrap_or(0);
    if ciphertext.is_empty() || version < 1 {
        return (StatusCode::BAD_REQUEST, "bad request").into_response();
    }
    let mut objects = state.objects.lock().expect("lock");
    let stored = objects.get(&object_id).map(|o| o.version).unwrap_or(0);
    let expected_next = stored + 1;
    if version != expected_next {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "detail": format!("stale version: expected {expected_next}, got {version}") })),
        )
            .into_response();
    }
    objects.insert(
        object_id.clone(),
        StoredObject {
            version,
            ciphertext,
        },
    );
    (
        StatusCode::OK,
        Json(json!({ "objectId": object_id, "version": version })),
    )
        .into_response()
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

// =============================================================================
// Helpers
// =============================================================================

/// A realistic team-shared subscription-token payload.
fn shared_payload() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "agent": "claude",
        "account": "team-shared",
        "auth": {
            "type": "oauth",
            "access_token": "sk-team-SHARED-secret-PROVENANCE-xyz789",
            "refresh_token": "rt_team_shared_445566"
        },
        "expiresAt": "2026-12-31T23:59:59Z",
        "last_refresh": "2026-06-16T10:00:00Z"
    }))
    .expect("payload serializes")
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

// =============================================================================
// The test
// =============================================================================

/// test_shared_object_syncs_through_client_with_provenance — a `SharedObject`
/// sealed + signed by the team's authorized refresher round-trips through the
/// REAL `VaultSyncClient` (refresher push → mock platform → member pull), and:
///
/// 1. the pulling member reconstructs it as a `SharedObject` (not a personal
///    object) via the tagged wire envelope, verifies M7 provenance against the
///    team's authorized refresher, and decrypts byte-identical plaintext;
/// 2. the platform only ever held opaque ciphertext (no plaintext secret bytes);
/// 3. a provenance-tampered shared object is REJECTED on pull (surfaced in the
///    report's `rejected` list) and never installed/opened by the member.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_shared_object_syncs_through_client_with_provenance() {
    let mock = start_mock().await;

    let dir_a = tempdir().expect("tempdir A (refresher)");
    let dir_b = tempdir().expect("tempdir B (member)");
    let creds_a = dir_a.path().join("credentials");
    let creds_b = dir_b.path().join("credentials");

    // --- Both vaults exist and are unlocked; collect their identity X25519 keys.
    let mut vault_a = ah_vault::Vault::open(&creds_a);
    vault_a.create(PASS_A).expect("create refresher vault");
    vault_a.unlock(PASS_A).expect("unlock refresher vault");
    let a_x25519 = vault_a.identity_x25519_public().expect("A x25519 pub");
    let a_ed25519 = vault_a.identity_ed25519_public().expect("A ed25519 pub");

    let mut vault_b = ah_vault::Vault::open(&creds_b);
    vault_b.create(PASS_B).expect("create member vault");
    vault_b.unlock(PASS_B).expect("unlock member vault");
    let b_x25519 = vault_b.identity_x25519_public().expect("B x25519 pub");

    // --- Refresher (A) creates the team with BOTH members and designates itself
    //     as the authorized refresher (its published Ed25519 key).
    let team_id = "eng";
    let members = vec![
        ("refresher".to_string(), a_x25519),
        ("member".to_string(), b_x25519),
    ];
    let team_key = vault_a.create_team(team_id, &members).expect("A creates team");
    vault_a
        .set_team_default_refresher(team_id, "refresher", a_ed25519)
        .expect("A designates itself as authorized refresher");

    // --- A seals a SIGNED shared credential (the refresher's signature is the
    //     M7 provenance) and records it in A's sync-state ledger for push.
    let payload = shared_payload();
    let object_id = vault_a
        .seal_shared_credential_signed(
            team_id,
            &team_key,
            "team-shared",
            "claude",
            &payload,
            "refresher",
        )
        .expect("A seals + signs shared credential");

    // --- B must know the team to verify provenance + unwrap the Team Key. Copy
    //     A's on-disk team.json to B (B unwraps the Team Key with ITS identity
    //     key from its own member record). This is the team-distribution step the
    //     real product performs out of band; the SECRET still syncs through the
    //     client below.
    let sanitized = "eng";
    let team_file_a = vault_a.paths().team_state_file(sanitized);
    let team_dir_b = vault_b.paths().team_dir(sanitized);
    std::fs::create_dir_all(&team_dir_b).expect("mkdir B team dir");
    std::fs::copy(&team_file_a, vault_b.paths().team_state_file(sanitized))
        .expect("copy team.json to member");

    // --- Refresher PUSH through the REAL client ------------------------------
    let transport_a =
        VaultSyncTransport::from_url(&mock.base_url, "bearer-a").expect("transport A");
    let client_a = VaultSyncClient::new(transport_a);
    let push_report = client_a
        .sync_once(&mut vault_a, SyncDirection::Push)
        .await
        .expect("refresher push");
    assert!(
        push_report.pushed.contains(&object_id),
        "refresher must push the shared object, got: {push_report:?}"
    );

    // The platform held only OPAQUE ciphertext: no plaintext secret bytes appear
    // in the stored payload (decode the hex the server kept verbatim).
    {
        let objects = mock.state.objects.lock().expect("lock");
        let stored = objects.get(&object_id).expect("object stored on mock");
        let raw = ah_vault::hex::decode(&stored.ciphertext).expect("stored hex decodes");
        for needle in [b"sk-team-SHARED".as_slice(), b"rt_team_shared".as_slice()] {
            assert!(
                !contains_subslice(&raw, needle),
                "platform must never hold plaintext secret bytes"
            );
        }
    }

    // --- Member has NO local copy before the pull ----------------------------
    assert!(
        vault_b.read_shared_object(&object_id).expect("read B shared").is_none(),
        "member must not have the shared object before pulling"
    );

    // --- Member PULL through the REAL client ---------------------------------
    let transport_b =
        VaultSyncTransport::from_url(&mock.base_url, "bearer-b").expect("transport B");
    let client_b = VaultSyncClient::new(transport_b);
    let pull_report = client_b
        .sync_once(&mut vault_b, SyncDirection::Pull)
        .await
        .expect("member pull");
    assert!(
        pull_report.pulled.contains(&object_id),
        "member must pull the shared object, got: {pull_report:?}"
    );
    assert!(
        pull_report.rejected.is_empty(),
        "a valid shared object must not be rejected, got: {pull_report:?}"
    );

    // The pulled object reconstructed as a SHARED object (carries the team id +
    // provenance) — not a personal object — and the member verifies provenance +
    // decrypts BYTE-IDENTICAL plaintext through the M7 verified-open path.
    let installed = vault_b
        .read_shared_object(&object_id)
        .expect("read installed shared")
        .expect("shared object installed");
    assert_eq!(
        installed.team_id, team_id,
        "installed object is team-tagged"
    );
    assert!(
        installed.provenance.is_some(),
        "provenance survived the round-trip"
    );

    let team_b = vault_b.read_team(team_id).expect("member reads team");
    let member_team_key = vault_b
        .unwrap_team_key_as_identity(team_id)
        .expect("member unwraps Team Key via its identity");
    let opened = vault_b
        .open_shared_object_verified(team_id, &object_id, &member_team_key)
        .expect("member opens VERIFIED shared object");
    assert_eq!(
        opened, payload,
        "member must decrypt the exact bytes the refresher sealed"
    );
    // And the standalone gate verifies too (belt and suspenders).
    installed
        .verify_provenance(&team_b)
        .expect("member verifies provenance against the authorized refresher");

    // ========================================================================
    // Tamper case: a provenance-corrupted shared object is REJECTED on pull.
    // ========================================================================
    // A relay injects a tampered-but-structurally-valid version at a higher
    // version number. The tampered object is the good signed object with one byte
    // of its sealed payload flipped: the wire envelope still decodes to a
    // SharedObject, but the refresher's signature no longer covers the bytes, so
    // the member's M7 provenance gate must reject it — without overwriting the
    // good local copy.
    let good = vault_a
        .read_shared_object(&object_id)
        .expect("read A good object")
        .expect("present");
    let mut tampered = good.clone();
    tampered.sealed_secret[0] ^= 0x01; // flip a payload byte after signing
    let tampered_wire = ah_vault_sync_client::objectkind::encode(
        &ah_vault_sync_client::WireObject::Shared(tampered),
    )
    .expect("encode tampered wire object");
    // Inject at version 2 so the member sees it as newer than its installed v1.
    mock.replace_ciphertext(&object_id, tampered_wire, 2);

    let pull2 = client_b
        .sync_once(&mut vault_b, SyncDirection::Pull)
        .await
        .expect("member pull v2 (tampered)");
    assert!(
        pull2.rejected.contains(&object_id),
        "a provenance-tampered shared object must be rejected on pull, got: {pull2:?}"
    );
    assert!(
        !pull2.pulled.contains(&object_id),
        "a rejected object must NOT be reported as pulled, got: {pull2:?}"
    );

    // The member still has the GOOD v1 plaintext — the tampered version was never
    // installed over it.
    let still_good = vault_b
        .open_shared_object_verified(team_id, &object_id, &member_team_key)
        .expect("member still opens the good version after rejecting the tampered one");
    assert_eq!(
        still_good, payload,
        "the good plaintext must survive a rejected tampered pull"
    );

    mock.stop().await;
}

// =============================================================================
// A pass pushes only what the platform does not have
// =============================================================================
//
// OBS-M16 (2026-12-01): `PUT /api/v1/vault/objects/{id}` ran at 0.96/s on the
// fleet hub, 51 % of it 409. Every daemon pass pushed every ledger object at
// its local version, which the platform already held, so each push was a 409,
// a GET, and a re-PUT at the next version, and every bump made the other
// hosts pull the object and bump it again. These tests count the PUTs the mock
// relay receives.

/// A vault with one personal object, unlocked.
fn personal_vault(dir: &std::path::Path) -> (ah_vault::Vault, String) {
    let mut vault = ah_vault::Vault::open(dir.join("credentials"));
    vault.create(PASS_A).expect("create vault");
    vault.unlock(PASS_A).expect("unlock vault");
    let id = ah_vault::object_id("work", "claude");
    vault.seal_personal_with_id(&id, b"{\"token\":\"one\"}").expect("seal");
    (vault, id)
}

fn client(mock: &MockServer) -> VaultSyncClient {
    VaultSyncClient::new(VaultSyncTransport::from_url(&mock.base_url, "bearer").expect("transport"))
}

fn platform_version(mock: &MockServer, id: &str) -> i64 {
    mock.state.objects.lock().expect("lock").get(id).map(|o| o.version).unwrap_or(0)
}

/// An object is pushed once; a pass with nothing changed pushes nothing and
/// leaves the version alone; a local change is pushed once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_unchanged_object_is_not_pushed_again() {
    let mock = start_mock().await;
    let dir = tempdir().expect("tempdir");
    let (mut vault, id) = personal_vault(dir.path());
    let client = client(&mock);

    client.sync_once(&mut vault, SyncDirection::Both).await.expect("first pass");
    assert_eq!(mock.puts(), 1, "the new object is pushed once");
    assert_eq!(platform_version(&mock, &id), 1);

    for pass in 2..=4 {
        let report = client.sync_once(&mut vault, SyncDirection::Both).await.expect("pass");
        assert_eq!(
            mock.puts(),
            1,
            "pass {pass} pushed an unchanged object: {report:?}"
        );
        assert!(report.conflicts.is_empty(), "pass {pass}: {report:?}");
    }
    assert_eq!(platform_version(&mock, &id), 1, "the version did not move");

    vault.seal_personal_with_id(&id, b"{\"token\":\"two\"}").expect("re-seal");
    let report = client.sync_once(&mut vault, SyncDirection::Both).await.expect("changed pass");
    assert_eq!(mock.puts(), 2, "the change is pushed once: {report:?}");
    assert_eq!(platform_version(&mock, &id), 2);
    client.sync_once(&mut vault, SyncDirection::Both).await.expect("quiet pass");
    assert_eq!(mock.puts(), 2);

    // An object the platform lost (a new or reset relay) after acknowledging
    // it at version 2 is a relay deletion (Credential-Threat-Model control
    // 8): the pass refuses it with an alert and uploads nothing, until the
    // user accepts the loss. Then it is pushed again, although it has not
    // changed here, once: after the accepted loss this relay acknowledged no
    // version, so the push walks the relay's counter back up to the version
    // the ledger acknowledged (2), one put per version (1 on base 0, then 2
    // on base 1), and records nothing below it: the ledger never goes back
    // (Platform-Login-and-Credential-Sync.md, "The ledger never goes back").
    mock.state.objects.lock().expect("lock").clear();
    let refused = client
        .sync_once(&mut vault, SyncDirection::Both)
        .await
        .expect("a pass refuses the lost object and goes on");
    assert!(
        refused.relay_integrity.len() == 1 && refused.relay_integrity[0].object_id() == id,
        "a reset relay is an alert until the loss is accepted: {refused:?}"
    );
    assert!(
        matches!(
            refused.ensure_relay_integrity(),
            Err(SyncError::RelayIntegrity { violations }) if violations == refused.relay_integrity
        ),
        "a caller that fails closed gets the alert as an error: {refused:?}"
    );
    assert_eq!(mock.puts(), 2, "nothing is uploaded over the alert");
    let accepted = client
        .accept_relay_loss(&vault, std::slice::from_ref(&id))
        .expect("accept the relay loss");
    assert_eq!(accepted, vec![id.clone()]);
    client
        .sync_once(&mut vault, SyncDirection::Both)
        .await
        .expect("pass after the accepted reset");
    assert_eq!(
        mock.puts(),
        4,
        "the platform's missing object is pushed once, at each version up to 2"
    );
    assert_eq!(
        platform_version(&mock, &id),
        2,
        "and stored again at the acknowledged version"
    );
    client.sync_once(&mut vault, SyncDirection::Both).await.expect("quiet pass");
    assert_eq!(mock.puts(), 4, "and then left alone");
    mock.stop().await;
}

/// The fleet's loop: two vaults sharing a team object, each running full
/// passes in turn. The version stays where the first push put it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_two_vaults_alternating_passes_keep_the_version_stable() {
    let mock = start_mock().await;
    let dir_a = tempdir().expect("tempdir A");
    let dir_b = tempdir().expect("tempdir B");
    let mut vault_a = ah_vault::Vault::open(dir_a.path().join("credentials"));
    vault_a.create(PASS_A).expect("create A");
    vault_a.unlock(PASS_A).expect("unlock A");
    let mut vault_b = ah_vault::Vault::open(dir_b.path().join("credentials"));
    vault_b.create(PASS_B).expect("create B");
    vault_b.unlock(PASS_B).expect("unlock B");
    let members = vec![
        (
            "refresher".to_string(),
            vault_a.identity_x25519_public().expect("A key"),
        ),
        (
            "member".to_string(),
            vault_b.identity_x25519_public().expect("B key"),
        ),
    ];
    let team_key = vault_a.create_team("eng", &members).expect("team");
    let a_ed25519 = vault_a.identity_ed25519_public().expect("A signer");
    vault_a
        .set_team_default_refresher("eng", "refresher", a_ed25519)
        .expect("refresher");
    let id = vault_a
        .seal_shared_credential_signed(
            "eng",
            &team_key,
            "team-shared",
            "claude",
            &shared_payload(),
            "refresher",
        )
        .expect("seal shared");
    std::fs::create_dir_all(vault_b.paths().team_dir("eng")).expect("team dir");
    std::fs::copy(
        vault_a.paths().team_state_file("eng"),
        vault_b.paths().team_state_file("eng"),
    )
    .expect("share team");

    let (client_a, client_b) = (client(&mock), client(&mock));
    client_a.sync_once(&mut vault_a, SyncDirection::Both).await.expect("A first");
    let pulled = client_b.sync_once(&mut vault_b, SyncDirection::Both).await.expect("B first");
    assert!(pulled.pulled.contains(&id), "{pulled:?}");
    for round in 1..=3 {
        let a = client_a.sync_once(&mut vault_a, SyncDirection::Both).await.expect("A pass");
        let b = client_b.sync_once(&mut vault_b, SyncDirection::Both).await.expect("B pass");
        assert_eq!(mock.puts(), 1, "round {round}: A {a:?}, B {b:?}");
    }
    assert_eq!(
        platform_version(&mock, &id),
        1,
        "no host bumped the version"
    );
    mock.stop().await;
}

/// A ledger written before `synced_version` existed has no copy marked as the
/// platform's. Its first pass pushes; the platform answers 409 for an object
/// it holds with the same content, and the client takes the platform's
/// version without a re-PUT. The pass after that pushes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_conflict_over_identical_content_takes_the_platform_version() {
    let mock = start_mock().await;
    let dir = tempdir().expect("tempdir");
    let (mut vault, id) = personal_vault(dir.path());
    let client = client(&mock);
    client.sync_once(&mut vault, SyncDirection::Both).await.expect("first pass");
    assert_eq!(mock.puts(), 1);

    // The ledger as an older `ah` wrote it: no `synced_version`.
    let mut ledger = vault.read_sync_state().expect("ledger");
    for object in ledger.objects.values_mut() {
        object.synced_version = None;
    }
    vault.write_sync_state_public(&ledger).expect("write ledger");

    let report = client.sync_once(&mut vault, SyncDirection::Both).await.expect("legacy pass");
    assert_eq!(mock.puts(), 2, "one push, refused with 409: {report:?}");
    assert!(report.conflicts.contains(&id), "{report:?}");
    assert!(
        !report.pushed.contains(&id),
        "no re-PUT of identical content: {report:?}"
    );
    assert_eq!(platform_version(&mock, &id), 1, "the version did not move");
    assert_eq!(
        vault.open_object(&id).expect("open"),
        b"{\"token\":\"one\"}"
    );

    client.sync_once(&mut vault, SyncDirection::Both).await.expect("next pass");
    assert_eq!(mock.puts(), 2, "now marked as the platform's copy");
    mock.stop().await;
}

/// Two copies of one vault (one user, two hosts) change the object while
/// apart, to the same version number. A filter on version numbers alone would
/// see equal versions and never reconcile them; the second push is refused,
/// and the conflict is resolved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_change_made_on_two_hosts_at_one_version_is_still_reconciled() {
    let mock = start_mock().await;
    let dir = tempdir().expect("tempdir");
    let (mut first, id) = personal_vault(dir.path());
    let client = client(&mock);
    client.sync_once(&mut first, SyncDirection::Both).await.expect("first pass");

    let second_dir = tempdir().expect("second host");
    copy_dir(
        &dir.path().join("credentials"),
        &second_dir.path().join("credentials"),
    );
    let mut second = ah_vault::Vault::open(second_dir.path().join("credentials"));
    second.unlock(PASS_A).expect("unlock the copy");

    first
        .seal_personal_with_id(&id, b"{\"token\":\"from-first\"}")
        .expect("first change");
    second
        .seal_personal_with_id(&id, b"{\"token\":\"from-second\"}")
        .expect("second change");
    client
        .sync_once(&mut first, SyncDirection::Both)
        .await
        .expect("first pushes v2");
    assert_eq!(platform_version(&mock, &id), 2);

    let report = client.sync_once(&mut second, SyncDirection::Both).await.expect("second pass");
    assert!(
        report.conflicts.contains(&id),
        "the equal-version change is a conflict: {report:?}"
    );
    let settled = client.sync_once(&mut first, SyncDirection::Both).await.expect("first again");
    let puts = mock.puts();
    client.sync_once(&mut second, SyncDirection::Both).await.expect("second again");
    client.sync_once(&mut first, SyncDirection::Both).await.expect("first quiet");
    assert_eq!(mock.puts(), puts, "settled: no more pushes ({settled:?})");
    assert_eq!(
        first.open_object(&id).expect("first opens"),
        second.open_object(&id).expect("second opens"),
        "both hosts hold the same content"
    );
    mock.stop().await;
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
