// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15 end-to-end: `ah credentials share <account> --team <team> --refresher
//! <member>` resolves a NON-SELF refresher's published Ed25519 key from the
//! platform team membership directory and designates that member as the
//! authorized refresher.
//!
//! The harness reuses the `shared_refresh_e2e.rs` mock-platform pattern but adds
//! the M15 **team membership directory** endpoint
//! (`GET /api/v1/vault/teams/{team}/members`). Two members of the same team live
//! under isolated `AH_HOME`/config roots, each with their own vault identity
//! keypair:
//!
//! - A (the sharer/operator) and B (the designated refresher) both create vaults.
//! - A creates the team (wrapping the Team Key to both members) and the team
//!   metadata (`team.json`) is copied to B (the platform would sync this opaque
//!   public metadata the same way it relays objects).
//! - The mock platform's directory publishes **B's** published Ed25519 key
//!   (marked the team's refresher). A holds a platform session for the mock URL.
//! - A runs the REAL `ah credentials share work --team eng --refresher bob`
//!   CLI. The CLI fetches B's published key from the directory and designates B
//!   (member id + B's Ed25519 key) as the authorized refresher for the object.
//!
//! Then we assert the cryptographic consequence (the actual M15 guarantee):
//!   * a version SIGNED BY B verifies for all members (it matches the designated
//!     key the CLI resolved from the directory), while
//!   * a version SIGNED BY A is rejected — A is not the authorized refresher, so
//!     A's signature does not verify against B's designated published key.
//!
//! No stubs / `#[ignore]`: the CLI really queries the directory over HTTP and
//! the verification is genuine Ed25519 provenance checking.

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
    routing::get,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{net::TcpListener, task::JoinHandle};

const PASSPHRASE_A: &str = "alice-operator-passphrase";
const PASSPHRASE_B: &str = "bob-refresher-passphrase";
const TEAM: &str = "eng";

// =============================================================================
// In-process mock platform: team membership directory (M15)
// =============================================================================

/// One published directory entry (public keys only).
#[derive(Clone)]
struct DirEntry {
    member_id: String,
    x25519_public: String,
    ed25519_public: String,
    is_refresher: bool,
}

#[derive(Clone, Default)]
struct MockState {
    /// team_id -> members.
    directory: Arc<Mutex<BTreeMap<String, Vec<DirEntry>>>>,
}

struct MockServer {
    base_url: String,
    handle: JoinHandle<()>,
    state: MockState,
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
        .route(
            "/api/v1/vault/teams/:team/members",
            get(list_members).post(publish_member),
        )
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock");
    });
    MockServer {
        base_url,
        handle,
        state,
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

async fn publish_member(
    State(state): State<MockState>,
    Path(team): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let entry = DirEntry {
        member_id: body.get("memberId").and_then(Value::as_str).unwrap_or_default().to_string(),
        x25519_public: body
            .get("x25519Public")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        ed25519_public: body
            .get("ed25519Public")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        is_refresher: body.get("isRefresher").and_then(Value::as_bool).unwrap_or(false),
    };
    let mut dir = state.directory.lock().expect("lock");
    dir.entry(team).or_default().push(entry);
    (StatusCode::OK, Json(json!({ "status": "ok" }))).into_response()
}

async fn list_members(
    State(state): State<MockState>,
    Path(team): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let dir = state.directory.lock().expect("lock");
    let members: Vec<Value> = dir
        .get(&team)
        .map(|entries| {
            entries
                .iter()
                .map(|e| {
                    json!({
                        "memberId": e.member_id,
                        "x25519Public": e.x25519_public,
                        "ed25519Public": e.ed25519_public,
                        "isRefresher": e.is_refresher,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({ "teamId": team, "members": members })),
    )
        .into_response()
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

/// Register a plaintext account + write its credential file, exactly as
/// `ah credentials import` would, so the subprocess `ah credentials share` can
/// read it.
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

/// Write a platform session entry for `server` into A's vault session store so
/// `ah credentials share --server <server>` can authenticate the directory query.
fn write_session(ah_home: &std::path::Path, server: &str) {
    use ah_cli::login::session::{SessionEntry, SessionStore};
    let creds = credentials_dir(ah_home);
    let path = SessionStore::path_in(&creds);
    let mut store = SessionStore::load(&path).expect("load session store");
    store.upsert(SessionEntry {
        server: server.to_string(),
        access_token: "test-access-token".to_string(),
        refresh_token: "test-refresh-token".to_string(),
        access_token_expires_at: None,
        device_name: Some("device-a".to_string()),
        kind: None,
    });
    store.save(&path).expect("save session store");
}

/// A shareable login (no refresh token): `ah credentials share` refuses a
/// single-holder (rotating) login (decision Q61 of `specs/Remote-LLM-Proxy.md`).
fn payload(token: &str) -> Value {
    json!({
        "agent": "codex",
        "account": "work",
        "auth": {
            "type": "api_key",
            "access_token": token,
            "token_type": "Bearer"
        },
        "expiresAt": "2026-12-31T23:59:59Z",
        "last_refresh": "2026-06-16T09:00:00Z"
    })
}

// =============================================================================
// The test
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_share_designates_nonself_refresher_from_directory() {
    let mock = start_mock().await;

    let dev_a = tempdir().expect("tempdir A");
    let dev_b = tempdir().expect("tempdir B");
    let creds_a = credentials_dir(dev_a.path());
    let creds_b = credentials_dir(dev_b.path());

    // --- Device B: create its vault; capture B's identity keys -----------------
    let (b_x25519, b_ed25519) = {
        let mut vb = ah_vault::Vault::open(&creds_b);
        vb.create_first_device(PASSPHRASE_B, "device-b").expect("B creates vault");
        let x = vb.identity_x25519_public().expect("B identity x25519");
        let e = vb.identity_ed25519_public().expect("B identity ed25519");
        (x, e)
    };

    // --- Device A: create its vault; capture A's identity keys -----------------
    let (a_x25519, a_ed25519) = {
        let mut va = ah_vault::Vault::open(&creds_a);
        va.create_first_device(PASSPHRASE_A, "device-a").expect("A creates vault");
        let x = va.identity_x25519_public().expect("A identity x25519");
        let e = va.identity_ed25519_public().expect("A identity ed25519");
        (x, e)
    };
    assert_ne!(a_ed25519, b_ed25519, "A and B have distinct identity keys");

    // --- Device A: create the team (both members) ------------------------------
    {
        let mut va = ah_vault::Vault::open(&creds_a);
        va.unlock(PASSPHRASE_A).expect("A unlock");
        let members = vec![
            ("alice".to_string(), a_x25519),
            ("bob".to_string(), b_x25519),
        ];
        va.create_team(TEAM, &members).expect("A creates team");
    }

    // Propagate the (public) team metadata to device B (the platform would sync
    // this opaque/public team metadata the same way it relays objects).
    {
        let src = creds_a.join("vault").join("teams").join("eng").join("team.json");
        let dst_dir = creds_b.join("vault").join("teams").join("eng");
        std::fs::create_dir_all(&dst_dir).expect("mkdir B team dir");
        std::fs::copy(&src, dst_dir.join("team.json")).expect("copy team.json to B");
    }

    // --- Publish B's key to the platform directory (B is the refresher) --------
    {
        let dir = &mock.state.directory;
        let mut d = dir.lock().expect("lock");
        d.entry(TEAM.to_string()).or_default().push(DirEntry {
            member_id: "bob".to_string(),
            x25519_public: ah_vault::hex::encode(&b_x25519),
            ed25519_public: ah_vault::hex::encode(&b_ed25519),
            is_refresher: true,
        });
        // Alice is also in the directory but not the refresher.
        d.entry(TEAM.to_string()).or_default().push(DirEntry {
            member_id: "alice".to_string(),
            x25519_public: ah_vault::hex::encode(&a_x25519),
            ed25519_public: ah_vault::hex::encode(&a_ed25519),
            is_refresher: false,
        });
    }

    // --- Device A: hold a platform session for the mock server -----------------
    write_session(dev_a.path(), &mock.base_url);

    // --- Device A: write the credential + share it, designating B --------------
    write_plaintext_account(dev_a.path(), "work", &payload("sk-team-shared-V1")).await;
    let (ok, out, err) = run_ah(
        dev_a.path(),
        PASSPHRASE_A,
        &[
            "credentials",
            "--json",
            "share",
            "work",
            "--team",
            TEAM,
            "--refresher",
            "bob",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(
        ok,
        "share --refresher bob failed\nstdout:\n{out}\nstderr:\n{err}"
    );
    assert!(
        out.contains("bob"),
        "share output names bob as the refresher: {out}"
    );

    let object_id = ah_vault::object_id("work", "codex");

    // --- Assert: A's vault designated BOB with BOB's published Ed25519 key -----
    let team_a = {
        let va = ah_vault::Vault::open(&creds_a);
        va.read_team(TEAM).expect("A reads team")
    };
    let designation = team_a.authorized_refresher(&object_id).expect("refresher designated");
    assert_eq!(
        designation.member_id, "bob",
        "bob is the designated refresher"
    );
    assert_eq!(
        designation.ed25519_public, b_ed25519,
        "the designation binds B's PUBLISHED Ed25519 key resolved from the directory"
    );

    // ----- Cryptographic guarantee: a B-signed version verifies for all members,
    //       while an A-signed version is rejected (A is not the refresher). -----

    // Unwrap the Team Key on B and seal a version SIGNED BY B (the authorized
    // refresher). It must verify against the designation the CLI installed.
    let mut vb = ah_vault::Vault::open(&creds_b);
    vb.unlock(PASSPHRASE_B).expect("B unlock");
    let b_team_key = vb.unwrap_team_key_as_identity(TEAM).expect("B unwraps Team Key");

    // B (the authorized refresher) seals a version SIGNED BY B through its vault
    // facade. The signing key is B's own identity Ed25519 key — the exact key the
    // CLI published + designated. It must verify against A's team metadata.
    vb.seal_shared_credential_signed(
        TEAM,
        &b_team_key,
        "work",
        "codex",
        br#"{"auth":{"access_token":"sk-team-shared-V2-by-bob"}}"#,
        "bob",
    )
    .expect("B seals a signed version");
    let b_signed = vb.read_shared_object(&object_id).expect("read B-signed").expect("present");

    // Verify against A's team metadata (which holds B's designation from the CLI).
    b_signed
        .verify_provenance(&team_a)
        .expect("B's signed version verifies against the directory-resolved designation");

    // An A-signed version must be REJECTED: A is not the authorized refresher, so
    // A's signature (under A's key) does not verify against B's designated
    // published key — even when A spoofs the `signer_id` field as "bob".
    let a_team_key = {
        let mut va = ah_vault::Vault::open(&creds_a);
        va.unlock(PASSPHRASE_A).expect("A unlock");
        va.unwrap_team_key_as_identity(TEAM).expect("A unwraps Team Key")
    };
    let a_signed = ah_vault::SharedObject::seal_signed(
        object_id.clone(),
        TEAM,
        &a_team_key,
        br#"{"auth":{"access_token":"sk-team-shared-by-ALICE"}}"#,
        "bob", // lie about the signer id
        // A non-B signer key (any key that is not the authorized refresher's is
        // rejected by verification, regardless of the claimed signer id).
        &ah_vault::ProvenanceSigner::generate(),
        5,
        1_750_000_000,
    )
    .expect("A seals a (non-authorized) signed version");
    assert!(
        matches!(
            a_signed.verify_provenance(&team_a),
            Err(ah_vault::VaultError::ProvenanceVerification(_))
        ),
        "an A-signed version must fail verification against B's designated key"
    );

    mock.stop().await;
}
