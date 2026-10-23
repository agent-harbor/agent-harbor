// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M21 -- the open `ah-rest-server` as a **blind vault
//! relay** (`specs/Credential-Minting-and-Sync.md`, "Open Server Blind Relay").
//!
//! Exact milestone test name:
//! [`test_open_server_relays_vault_objects_blind`].
//!
//! The test boots the REAL server (`Server::with_state`, multi-tenant mode so
//! two distinct owners exist, JWT-authenticated like a hosted caller) and
//! drives `PUT/GET /api/v1/vault/objects[/{id}]` over HTTP. Nothing is mocked:
//! the handler, the router, the tenant middleware and the on-disk store are the
//! production code. The only substitution is the storage directory
//! (`AH_VAULT_OBJECTS_DIR`, the handler's documented test override) so the run
//! writes to a temp dir; the test then reads that directory to prove what the
//! server holds.
//!
//! "Blind" is asserted by sending ciphertext that is not valid under any key and
//! getting it back byte-identical from the response and from the stored file, so
//! the server cannot be validating, decrypting or transforming it. All fixtures
//! are invented.

use std::path::Path;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

const JWT_SECRET: &str = "vault-relay-test-secret-0123456789abcdef";
const OWNER_A: &str = "11111111-1111-1111-1111-111111111111";
const OWNER_B: &str = "22222222-2222-2222-2222-222222222222";

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

/// A bearer token for a user of organization `org_id`.
fn bearer(org_id: &str) -> String {
    let claims = Claims {
        sub: format!("user-{org_id}"),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
    };
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode the test JWT");
    format!("Bearer {token}")
}

/// Every file under `dir`, as `(relative path, contents)`.
fn files_under(dir: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
                out.push((rel, text));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

/// A put request body.
fn put_body(ciphertext: &str, version: i64, base: Option<i64>) -> Value {
    match base {
        Some(base) => json!({"ciphertext": ciphertext, "version": version, "baseVersion": base}),
        None => json!({"ciphertext": ciphertext, "version": version}),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_open_server_relays_vault_objects_blind() {
    let store = tempfile::tempdir().expect("relay store dir");
    // The handler reads this per request; this binary runs this single test, so
    // nothing else can observe the variable.
    std::env::set_var("AH_VAULT_OBJECTS_DIR", store.path());

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server dependencies");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind the server");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = Client::builder().timeout(Duration::from_secs(10)).build().expect("client");
    let healthz = format!("{base}/api/v1/healthz");
    let mut healthy = false;
    for _ in 0..200 {
        if http.get(&healthz).send().await.is_ok_and(|r| r.status().is_success()) {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(healthy, "the server never became healthy at {healthz}");

    let objects = format!("{base}/api/v1/vault/objects");
    let (a, b) = (bearer(OWNER_A), bearer(OWNER_B));

    // The "sealed" payloads: opaque hex that is NOT a valid ciphertext under any
    // key. A relay that validated, decrypted or re-encoded it could not return it
    // untouched. (That a REAL sealed credential leaves no plaintext on the relay
    // is asserted end to end in credentials_sync_policy_m21.rs.)
    let opaque_v1 = "00ff10ee20dd30cc40bb50aa60998877deadbeefcafe";
    let opaque_v2 = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let id = "acct_alice_example.test_claude";

    // --- unauthenticated callers are refused -------------------------------
    let anonymous = http
        .put(format!("{objects}/{id}"))
        .json(&put_body(opaque_v1, 1, None))
        .send()
        .await
        .expect("anonymous put");
    assert_eq!(
        anonymous.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated PUT must be refused"
    );
    assert_eq!(
        http.get(&objects).send().await.expect("anonymous list").status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated list must be refused"
    );

    // --- PUT / GET: ciphertext stored and returned verbatim ----------------
    let created = http
        .put(format!("{objects}/{id}"))
        .header("Authorization", &a)
        .json(&put_body(opaque_v1, 1, None))
        .send()
        .await
        .expect("first put");
    assert_eq!(
        created.status(),
        StatusCode::OK,
        "a first write at version 1 is accepted"
    );
    let created: Value = created.json().await.expect("put body");
    assert_eq!(created["objectId"], id);
    assert_eq!(created["version"], 1);

    let fetched: Value = http
        .get(format!("{objects}/{id}"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("get")
        .json()
        .await
        .expect("get body");
    assert_eq!(
        fetched["ciphertext"], opaque_v1,
        "the ciphertext is returned byte-identical"
    );
    assert_eq!(fetched["version"], 1);

    // --- list: ids + versions only, no ciphertext ---------------------------
    let listed: Value = http
        .get(&objects)
        .header("Authorization", &a)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("list body");
    let rows = listed["objects"].as_array().expect("objects array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["objectId"], id);
    assert_eq!(rows[0]["version"], 1);
    assert!(
        rows[0].get("ciphertext").is_none(),
        "the listing must not carry ciphertext: {listed}"
    );

    // --- owner scoping -------------------------------------------------------
    let foreign_list: Value = http
        .get(&objects)
        .header("Authorization", &b)
        .send()
        .await
        .expect("foreign list")
        .json()
        .await
        .expect("foreign list body");
    assert_eq!(
        foreign_list["objects"].as_array().map(Vec::len),
        Some(0),
        "owner B must not see owner A's objects: {foreign_list}"
    );
    let foreign_get = http
        .get(format!("{objects}/{id}"))
        .header("Authorization", &b)
        .send()
        .await
        .expect("foreign get");
    assert_eq!(
        foreign_get.status(),
        StatusCode::NOT_FOUND,
        "owner B cannot read owner A's object"
    );
    // The same id is a different object for owner B: it starts again at version 1
    // and does not disturb owner A's.
    let foreign_put = http
        .put(format!("{objects}/{id}"))
        .header("Authorization", &b)
        .json(&put_body("0badc0de", 1, None))
        .send()
        .await
        .expect("foreign put");
    assert_eq!(
        foreign_put.status(),
        StatusCode::OK,
        "owner B has its own namespace"
    );
    let still_a: Value = http
        .get(format!("{objects}/{id}"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("re-get")
        .json()
        .await
        .expect("re-get body");
    assert_eq!(
        still_a["ciphertext"], opaque_v1,
        "owner B's write left owner A's object alone"
    );

    // --- optimistic concurrency ---------------------------------------------
    let put = |version: i64, base: Option<i64>, body: &'static str| {
        let http = http.clone();
        let url = format!("{objects}/{id}");
        let auth = a.clone();
        async move {
            http.put(url)
                .header("Authorization", auth)
                .json(&put_body(body, version, base))
                .send()
                .await
                .expect("put")
                .status()
        }
    };
    assert_eq!(
        put(1, None, opaque_v2).await,
        StatusCode::CONFLICT,
        "re-writing version 1 conflicts"
    );
    assert_eq!(
        put(3, Some(1), opaque_v2).await,
        StatusCode::CONFLICT,
        "skipping a version conflicts"
    );
    assert_eq!(
        put(2, Some(0), opaque_v2).await,
        StatusCode::CONFLICT,
        "a stale base version conflicts"
    );
    assert_eq!(
        put(2, Some(1), opaque_v2).await,
        StatusCode::OK,
        "version + 1 over the right base is accepted"
    );
    assert_eq!(
        put(3, Some(1), opaque_v2).await,
        StatusCode::CONFLICT,
        "a base behind the stored version conflicts"
    );
    assert_eq!(
        put(0, None, opaque_v2).await,
        StatusCode::BAD_REQUEST,
        "version below 1 is malformed"
    );
    assert_eq!(
        put(3, None, "").await,
        StatusCode::BAD_REQUEST,
        "an empty ciphertext is malformed"
    );
    let after_conflicts: Value = http
        .get(format!("{objects}/{id}"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("get after conflicts")
        .json()
        .await
        .expect("get body");
    assert_eq!(
        after_conflicts["version"], 2,
        "rejected writes never advance the object"
    );
    assert_eq!(after_conflicts["ciphertext"], opaque_v2);

    // --- ids that could escape the store are refused --------------------------
    for hostile in ["..%2F..%2Fescape", "a%5Cb", ".."] {
        let status = http
            .put(format!("{objects}/{hostile}"))
            .header("Authorization", &a)
            .json(&put_body(opaque_v1, 1, None))
            .send()
            .await
            .expect("hostile put")
            .status();
        assert!(
            status.is_client_error(),
            "object id {hostile:?} must be refused, got {status}"
        );
    }

    // --- what the server actually holds ---------------------------------------
    let on_disk = files_under(store.path());
    assert!(
        !on_disk.is_empty(),
        "the relay stored the objects under its directory"
    );
    let a_file = on_disk
        .iter()
        .find(|(path, _)| path.starts_with(OWNER_A) && path.ends_with(&format!("{id}.json")))
        .unwrap_or_else(|| {
            panic!("owner A's object is stored under its own directory: {on_disk:?}")
        });
    assert!(
        a_file.1.contains(opaque_v2),
        "the stored file holds the ciphertext verbatim"
    );
    assert!(
        on_disk.iter().any(|(path, _)| path.starts_with(OWNER_B)),
        "owner B's object lives under owner B's directory"
    );
    for (path, _) in &on_disk {
        assert!(
            !path.contains("..") && !path.contains("escape"),
            "no hostile id produced a file: {path}"
        );
    }

    serving.abort();
    for handle in abort_handles.drain(..) {
        handle.abort();
    }
}
