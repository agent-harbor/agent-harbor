// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 end-to-end: share a credential to a team, refresh it as the authorized
//! refresher, and propagate the new SIGNED version through the M4 mock-platform
//! relay to another member who verifies the provenance signature and decrypts.
//!
//! This reuses the `vault_sync_e2e.rs` mock-platform pattern: an in-process
//! `axum` blind-relay object store (PUT/GET ciphertext + version) that never sees
//! plaintext. Two **members of the same team** live under two isolated
//! `AH_HOME`/config roots, each with their own vault identity keypair:
//!
//! - The team is created (library) wrapping the Team Key to BOTH members' X25519
//!   identity keys, and Alice (device A) is designated the authorized refresher.
//! - Device A runs the real `ah credentials share` CLI to seal + SIGN the shared
//!   credential, then "uploads" the opaque `SharedObject` JSON to the mock relay.
//! - Device A then **refreshes** the credential (a second signed version at a
//!   bumped version) and uploads that.
//! - Device B (member, not the refresher) downloads the latest version from the
//!   relay, installs it, and **verifies the refresher signature against Alice's
//!   published Ed25519 key before decrypting** — recovering byte-identical
//!   refreshed plaintext.
//!
//! A genuine cryptographic propagation: the relay only moved opaque ciphertext +
//! a signature, and the member's trust comes from verifying that signature, not
//! from any server ACL. No stubs / `#[ignore]`.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::process::Command;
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

const PASSPHRASE_A: &str = "alice-refresher-passphrase";
const PASSPHRASE_B: &str = "bob-member-passphrase";
const TEAM: &str = "eng";

// =============================================================================
// In-process mock platform vault object store (blind relay)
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
    handle: JoinHandle<()>,
}

impl MockServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_mock() -> MockServer {
    let state = MockState::default();
    let app = Router::new()
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock");
    });
    MockServer { base_url, handle }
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
    if version != stored + 1 {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "detail": format!("stale: expected {}, got {version}", stored + 1) })),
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
            Json(
                json!({ "objectId": object_id, "version": o.version, "ciphertext": o.ciphertext }),
            ),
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

fn credentials_dir(ah_home: &std::path::Path) -> std::path::PathBuf {
    ah_home.join("credentials")
}

/// Run `ah <args>` with `AH_HOME`/`HOME` isolated to `ah_home`.
fn run_ah(ah_home: &std::path::Path, passphrase: &str, args: &[&str]) -> (bool, String, String) {
    let xdg_config_home = ah_home.join(".xdg-config");
    let xdg_data_home = ah_home.join(".xdg-data");
    let xdg_state_home = ah_home.join(".xdg-state");
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env("XDG_CONFIG_HOME", &xdg_config_home)
        .env("XDG_DATA_HOME", &xdg_data_home)
        .env("XDG_STATE_HOME", &xdg_state_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_DAEMON_DB_PATH")
        .env("AH_VAULT_PASSPHRASE", passphrase)
        .reliable_output()
        .expect("spawn ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// A `CredentialsConfig` whose storage dir resolves to `<ah_home>/credentials`,
/// matching what the `ah` subprocess resolves from `AH_HOME`.
fn creds_config(ah_home: &std::path::Path) -> ah_credentials::CredentialsConfig {
    let mut config =
        ah_credentials::CredentialsConfig::default().with_base_config_dir(ah_home.to_path_buf());
    config.ah_home_override = Some(ah_home.to_path_buf());
    assert_eq!(
        config.storage_dir().expect("test credentials storage dir"),
        ah_home.join("credentials"),
        "test setup must use the same isolated AH_HOME that the spawned CLI receives"
    );
    config
}

/// Register a plaintext account + write its credential file through the
/// `ah-credentials` API, exactly as `ah credentials import` would, so the
/// subprocess `ah credentials share` can read it. Re-running it overwrites the
/// credential payload (the M7 refresh step).
async fn write_plaintext_account(ah_home: &std::path::Path, account: &str, payload: &Value) {
    use ah_credentials::storage::write_account_credentials;
    use ah_credentials::{Account, AccountRegistry, AgentSoftware};

    let config = creds_config(ah_home);
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.expect("load registry");

    let acct = Account::new(account.to_string(), AgentSoftware::Codex);
    if registry
        .find_account_by_name_and_agent(account, &AgentSoftware::Codex)
        .await
        .is_none()
    {
        registry.add_account(acct.clone()).await.expect("add account");
        registry.save().await.expect("save registry");
    }
    write_account_credentials(&config, &acct, payload, None, None)
        .await
        .expect("write credential file");
}

/// A shareable login (no refresh token): `ah credentials share` refuses a
/// single-holder (rotating) login (decision Q61 of `specs/Remote-LLM-Proxy.md`).
fn refreshed_payload(token: &str, last_refresh: &str) -> Value {
    json!({
        "agent": "codex",
        "account": "work",
        "auth": {
            "type": "api_key",
            "access_token": token,
            "token_type": "Bearer"
        },
        "expiresAt": "2026-12-31T23:59:59Z",
        "last_refresh": last_refresh
    })
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Upload a shared object's opaque JSON to the mock relay as the next version.
async fn relay_put(base_url: &str, object_id: &str, object: &ah_vault::SharedObject, version: i64) {
    let json = serde_json::to_vec(object).expect("ser shared object");
    let ciphertext = ah_vault::hex::encode(&json);
    let client = reqwest::Client::new();
    let resp = client
        .put(format!("{base_url}/api/v1/vault/objects/{object_id}"))
        .header("authorization", "Bearer test-token")
        .json(&json!({ "ciphertext": ciphertext, "version": version }))
        .send()
        .await
        .expect("relay put");
    assert!(
        resp.status().is_success(),
        "relay put failed: {}",
        resp.status()
    );
}

/// Download the latest version of a shared object from the mock relay.
async fn relay_get(base_url: &str, object_id: &str) -> (ah_vault::SharedObject, i64) {
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{base_url}/api/v1/vault/objects/{object_id}"))
        .header("authorization", "Bearer test-token")
        .send()
        .await
        .expect("relay get");
    assert!(
        resp.status().is_success(),
        "relay get failed: {}",
        resp.status()
    );
    let body: Value = resp.json().await.expect("relay get json");
    let version = body.get("version").and_then(Value::as_i64).expect("version");
    let ciphertext = body.get("ciphertext").and_then(Value::as_str).expect("ciphertext");
    let bytes = ah_vault::hex::decode(ciphertext).expect("hex decode");
    let object: ah_vault::SharedObject =
        serde_json::from_slice(&bytes).expect("parse shared object");
    // The relay only ever held opaque ciphertext: no plaintext secret bytes.
    assert!(
        !contains_subslice(&bytes, b"sk-team-shared"),
        "relay must hold only opaque ciphertext"
    );
    (object, version)
}

// =============================================================================
// The test
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_share_then_refresh_propagates_to_members() {
    let mock = start_mock().await;

    let dev_a = tempdir().expect("tempdir A");
    let dev_b = tempdir().expect("tempdir B");
    let creds_a = credentials_dir(dev_a.path());
    let creds_b = credentials_dir(dev_b.path());

    // --- Device B: create its vault first so we know B's identity X25519 key ---
    let b_x25519 = {
        let mut vb = ah_vault::Vault::open(&creds_b);
        vb.create_first_device(PASSPHRASE_B, "device-b").expect("B creates vault");
        vb.identity_x25519_public().expect("B identity x25519")
    };

    // --- Device A: create its vault; capture A's identity keys -----------------
    let (a_x25519, a_ed25519) = {
        let mut va = ah_vault::Vault::open(&creds_a);
        va.create_first_device(PASSPHRASE_A, "device-a").expect("A creates vault");
        let x = va.identity_x25519_public().expect("A identity x25519");
        let e = va.identity_ed25519_public().expect("A identity ed25519");
        (x, e)
    };

    // --- Device A: create the team (both members) and designate A as refresher -
    {
        let mut va = ah_vault::Vault::open(&creds_a);
        va.unlock(PASSPHRASE_A).expect("A unlock");
        let members = vec![
            ("alice".to_string(), a_x25519),
            ("bob".to_string(), b_x25519),
        ];
        va.create_team(TEAM, &members).expect("A creates team");
        // Alice is the authorized refresher, bound to her published Ed25519 key.
        va.set_team_default_refresher(TEAM, "alice", a_ed25519)
            .expect("designate refresher");
    }

    // The team state (public metadata: wrapped Team Key per member + the refresher
    // designation) propagates to device B. Copy team.json — the platform would
    // sync this the same way it relays objects; it is opaque/public team metadata.
    {
        let src = creds_a.join("vault").join("teams").join("eng").join("team.json");
        let dst_dir = creds_b.join("vault").join("teams").join("eng");
        std::fs::create_dir_all(&dst_dir).expect("mkdir B team dir");
        std::fs::copy(&src, dst_dir.join("team.json")).expect("copy team.json to B");
    }

    // --- Device A: write the credential + share it via the REAL ah CLI ---------
    let v1_payload = refreshed_payload("sk-team-shared-V1-aaa111", "2026-06-16T09:00:00Z");
    write_plaintext_account(dev_a.path(), "work", &v1_payload).await;

    let (ok, out, err) = run_ah(
        dev_a.path(),
        PASSPHRASE_A,
        &["credentials", "--json", "share", "work", "--team", TEAM],
    );
    assert!(ok, "share failed\nstdout:\n{out}\nstderr:\n{err}");
    let object_id = ah_vault::object_id("work", "codex");

    // The CLI default refresher is the sharer ("self"); align the team's refresher
    // designation key to A's Ed25519 (the share command set a per-secret override
    // under id "self" with A's key — verification uses the key, not the id). To
    // verify on B against a stable id, designate the per-secret override on B's
    // copy to A's published key under the same id the object was signed with.
    // (The object's provenance.signer_id is "self"; the authoritative check is the
    // KEY, which is A's Ed25519 — already the default refresher we set.)

    // --- Device A: upload the signed v1 to the relay --------------------------
    let v1_obj = {
        let va = ah_vault::Vault::open(&creds_a);
        va.read_shared_object(&object_id).expect("read v1").expect("v1 present")
    };
    assert!(v1_obj.provenance.is_some(), "shared object must be signed");
    relay_put(&mock.base_url, &object_id, &v1_obj, 1).await;

    // --- Device A: REFRESH the credential (new token) and re-share -------------
    let v2_payload = refreshed_payload("sk-team-shared-V2-bbb222", "2026-06-16T12:30:00Z");
    write_plaintext_account(dev_a.path(), "work", &v2_payload).await;
    let (ok, out, err) = run_ah(
        dev_a.path(),
        PASSPHRASE_A,
        &["credentials", "--json", "share", "work", "--team", TEAM],
    );
    assert!(ok, "refresh-share failed\nstdout:\n{out}\nstderr:\n{err}");

    let v2_obj = {
        let va = ah_vault::Vault::open(&creds_a);
        va.read_shared_object(&object_id).expect("read v2").expect("v2 present")
    };
    let v2_prov = v2_obj.provenance.as_ref().expect("v2 signed");
    assert_eq!(v2_prov.version, 2, "refresh bumps the signed version");
    relay_put(&mock.base_url, &object_id, &v2_obj, 2).await;

    // --- Device B (member): download the latest, verify signature, decrypt -----
    let (pulled, version) = relay_get(&mock.base_url, &object_id).await;
    assert_eq!(version, 2, "B pulls the refreshed version");

    // Install the pulled object into B's vault objects dir (blind-relay install).
    {
        let objects_dir = creds_b.join("vault").join("objects");
        std::fs::create_dir_all(&objects_dir).expect("mkdir B objects");
        std::fs::write(
            objects_dir.join(format!("{object_id}.json")),
            serde_json::to_vec_pretty(&pulled).expect("ser pulled"),
        )
        .expect("install pulled object");
    }

    // B unlocks its own vault, gets the Team Key via ITS identity key, then
    // verifies the refresher signature against the team's authorized refresher
    // (Alice's published Ed25519 key) BEFORE decrypting.
    let mut vb = ah_vault::Vault::open(&creds_b);
    vb.unlock(PASSPHRASE_B).expect("B unlock");
    let b_team_key = vb.unwrap_team_key_as_identity(TEAM).expect("B unwraps Team Key");

    let team_b = vb.read_team(TEAM).expect("B reads team");
    // Cryptographic gate: provenance must verify against the authorized refresher.
    pulled.verify_provenance(&team_b).expect("B verifies refresher provenance");

    let opened = pulled.open_verified(&team_b, &b_team_key).expect("B opens verified");
    let opened_value: Value = serde_json::from_slice(&opened).expect("parse opened");
    assert_eq!(
        opened_value, v2_payload,
        "member B recovers the exact REFRESHED plaintext the refresher signed"
    );

    // NEGATIVE: a non-authorized member's forged version (signed with B's own key,
    // relayed to B) is rejected cryptographically even though B is a member.
    {
        let b_ed25519 = vb.identity_ed25519_public().expect("B ed25519");
        assert_ne!(b_ed25519, a_ed25519, "B's key differs from the refresher's");
        // B forges a version signed with B's key (a malicious member write).
        let forged = ah_vault::SharedObject::seal_signed(
            object_id.clone(),
            TEAM,
            &b_team_key,
            b"{\"auth\":{\"access_token\":\"sk-team-shared-FORGED\"}}",
            "alice", // lie about the signer
            // Signed with a non-Alice identity key (stands in for any member who
            // is not the authorized refresher).
            &ah_vault::ProvenanceSigner::generate(),
            3,
            1_750_000_999,
        )
        .expect("forge");
        assert!(
            matches!(
                forged.verify_provenance(&team_b),
                Err(ah_vault::VaultError::ProvenanceVerification(_))
            ),
            "a non-refresher's relayed write must fail cryptographic verification"
        );
    }

    mock.stop().await;
}

/// Decision Q61, regression: `ah credentials share` sealed any account for the
/// team, so a rotating login (here a Codex ChatGPT login, then an OpenCode
/// one whose refresh token sits under `refresh`) reached every member, each
/// of whose agents refreshes it, revoking the token family. The share is now
/// refused with `single_holder_login_not_distributed` before anything is
/// sealed: no shared object, no refresher designation, no sync-state entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_share_refuses_a_rotating_login() {
    use ah_credentials::storage::write_account_credentials;
    use ah_credentials::{Account, AccountRegistry, AgentSoftware};

    let dev_a = tempdir().expect("tempdir A");
    let creds_a = credentials_dir(dev_a.path());
    {
        let mut va = ah_vault::Vault::open(&creds_a);
        va.create_first_device(PASSPHRASE_A, "device-a").expect("A creates vault");
        let x = va.identity_x25519_public().expect("A identity x25519");
        let e = va.identity_ed25519_public().expect("A identity ed25519");
        va.create_team(TEAM, &[("alice".to_string(), x)]).expect("A creates team");
        va.set_team_default_refresher(TEAM, "alice", e).expect("designate refresher");
    }

    let config = creds_config(dev_a.path());
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.expect("load registry");
    // Fake test values only.
    let logins = [
        (
            "chatgpt",
            AgentSoftware::Codex,
            json!({
                "auth_mode": "chatgpt",
                "tokens": {
                    "access_token": "fake-share-access-0001",
                    "refresh_token": "fake-share-refresh-0001",
                    "account_id": "fake-account",
                },
            }),
        ),
        (
            "oc",
            AgentSoftware::Opencode,
            json!({
                "openai": {
                    "type": "oauth",
                    "refresh": "fake-share-refresh-0002",
                    "access": "fake-share-access-0002",
                    "expires": 1,
                },
            }),
        ),
    ];
    for (name, agent, login) in &logins {
        let account = Account::new(name.to_string(), *agent);
        registry.add_account(account.clone()).await.expect("add account");
        registry.save().await.expect("save registry");
        write_account_credentials(&config, &account, login, None, None)
            .await
            .expect("write credential file");
    }

    for (name, agent, _) in &logins {
        let (ok, out, err) = run_ah(
            dev_a.path(),
            PASSPHRASE_A,
            &["credentials", "--json", "share", name, "--team", TEAM],
        );
        assert!(
            !ok && err.contains("single_holder_login_not_distributed"),
            "sharing {name} is refused\nstdout:\n{out}\nstderr:\n{err}"
        );
        assert!(
            !out.contains("fake-share-") && !err.contains("fake-share-"),
            "no token is printed"
        );
        let object_id = ah_vault::object_id(name, agent.cli_arg());
        let vault = ah_vault::Vault::open(&creds_a);
        assert!(
            vault.read_shared_object(&object_id).expect("read").is_none(),
            "{name}: nothing was sealed for the team"
        );
        assert!(
            !vault.read_sync_state().expect("sync state").objects.contains_key(&object_id),
            "{name}: nothing was queued for sync"
        );
        assert!(
            !vault.team_shares_object(TEAM, &object_id).expect("team"),
            "{name}: no refresher was designated for it"
        );
    }
}
