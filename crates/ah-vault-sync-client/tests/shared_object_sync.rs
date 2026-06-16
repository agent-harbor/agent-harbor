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

use ah_vault_sync_client::{SyncDirection, VaultSyncClient, VaultSyncTransport};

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
}

struct MockServer {
    base_url: String,
    state: MockState,
    handle: JoinHandle<()>,
}

impl MockServer {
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
