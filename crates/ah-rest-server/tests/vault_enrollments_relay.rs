// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M7 (G2) -- the open `ah-rest-server` as a **blind device
//! enrollment relay** (`/api/v1/vault/enrollments`,
//! `specs/Self-Hosted-Fleet.md` § 3.6.1).
//!
//! Exact test name: [`test_enrollment_relay_is_authenticated_scoped_bounded_and_blind`].
//!
//! The test boots the REAL server (`Server::with_state`, multi-tenant mode so
//! two distinct owners exist, JWT-authenticated like a hosted caller) and drives
//! the endpoints over HTTP. Nothing is mocked: the handler, the router, the
//! tenant middleware and the on-disk store are the production code. The only
//! substitution is the storage directory (`AH_VAULT_ENROLLMENTS_DIR`, the
//! handler's documented override) so the run writes to a temp dir; the test
//! reads that directory to prove what the server holds.
//!
//! The documents are opaque on purpose: the "request" and "grant" are not valid
//! enrollment documents under any key, and must come back byte-identical, so the
//! server cannot be validating, decrypting or transforming them. The hostile ids
//! and the oversize document are the inputs an attacker on the network would send.
//! All fixtures are invented.

use std::path::Path;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

const JWT_SECRET: &str = "vault-enrollment-relay-test-secret-0123456789";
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

#[tokio::test(flavor = "multi_thread")]
async fn test_enrollment_relay_is_authenticated_scoped_bounded_and_blind() {
    let store = tempfile::tempdir().expect("relay store dir");
    // The handler reads this per request; this binary runs this single test.
    std::env::set_var("AH_VAULT_ENROLLMENTS_DIR", store.path());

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

    let root = format!("{base}/api/v1/vault/enrollments");
    let (a, b) = (bearer(OWNER_A), bearer(OWNER_B));
    let request = |id: &str| json!({ "request": { "id": id, "name": "invented-laptop", "opaque": "00ff10ee20dd" } });
    let grant = json!({ "grant": { "opaque": "deadbeefcafe", "nested": { "n": 1 } } });

    // --- every verb refuses an unauthenticated caller ----------------------
    let anonymous = [
        http.post(&root).json(&request("anon")).send().await.expect("anon post"),
        http.get(&root).send().await.expect("anon list"),
        http.get(format!("{root}/anon")).send().await.expect("anon get"),
        http.put(format!("{root}/anon/grant"))
            .json(&grant)
            .send()
            .await
            .expect("anon grant"),
        http.delete(format!("{root}/anon")).send().await.expect("anon delete"),
    ];
    for response in anonymous {
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated calls are refused"
        );
    }

    // --- post, duplicate, get ---------------------------------------------------
    let created = http
        .post(&root)
        .header("Authorization", &a)
        .json(&request("devone"))
        .send()
        .await
        .expect("post");
    assert_eq!(created.status(), StatusCode::CREATED);
    let duplicate = http
        .post(&root)
        .header("Authorization", &a)
        .json(&request("devone"))
        .send()
        .await
        .expect("dup");
    assert_eq!(
        duplicate.status(),
        StatusCode::CONFLICT,
        "an id cannot be re-posted"
    );
    let fetched: Value = http
        .get(format!("{root}/devone"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("get")
        .json()
        .await
        .expect("body");
    assert_eq!(
        fetched["request"]["opaque"], "00ff10ee20dd",
        "the request comes back verbatim: {fetched}"
    );
    assert!(fetched.get("grant").is_none(), "no grant before approval");

    // --- ids that could escape the store, and documents that are too large ---
    for hostile in ["", "a/b", "..", "a.b", "x y", &"z".repeat(65)] {
        let status = http
            .post(&root)
            .header("Authorization", &a)
            .json(&request(hostile))
            .send()
            .await
            .expect("hostile post")
            .status();
        assert!(
            status.is_client_error(),
            "request id {hostile:?} must be refused, got {status}"
        );
    }
    for hostile in ["..%2F..%2Fescape", "a%5Cb", ".."] {
        let status = http
            .put(format!("{root}/{hostile}/grant"))
            .header("Authorization", &a)
            .json(&grant)
            .send()
            .await
            .expect("hostile grant")
            .status();
        assert!(
            status.is_client_error(),
            "path id {hostile:?} must be refused, got {status}"
        );
    }
    let oversize = json!({ "request": { "id": "big", "blob": "x".repeat(300 * 1024) } });
    let status = http
        .post(&root)
        .header("Authorization", &a)
        .json(&oversize)
        .send()
        .await
        .expect("big")
        .status();
    assert!(
        status.is_client_error(),
        "a document over the bound is refused, got {status}"
    );
    let status = http
        .put(format!("{root}/devone/grant"))
        .header("Authorization", &a)
        .json(&json!({ "grant": { "blob": "x".repeat(300 * 1024) } }))
        .send()
        .await
        .expect("big grant")
        .status();
    assert!(
        status.is_client_error(),
        "a grant over the bound is refused, got {status}"
    );

    // --- owner scoping: B sees nothing of A's and can neither grant nor delete --
    let foreign_list: Value = http
        .get(&root)
        .header("Authorization", &b)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("body");
    assert_eq!(
        foreign_list["requests"].as_array().map(Vec::len),
        Some(0),
        "{foreign_list}"
    );
    let foreign_get = http
        .get(format!("{root}/devone"))
        .header("Authorization", &b)
        .send()
        .await
        .expect("get")
        .status();
    assert_eq!(foreign_get, StatusCode::NOT_FOUND);
    let foreign_grant = http
        .put(format!("{root}/devone/grant"))
        .header("Authorization", &b)
        .json(&grant)
        .send()
        .await
        .expect("grant")
        .status();
    assert_eq!(
        foreign_grant,
        StatusCode::NOT_FOUND,
        "another owner cannot answer A's request"
    );
    http.delete(format!("{root}/devone"))
        .header("Authorization", &b)
        .send()
        .await
        .expect("delete");
    let still: Value = http
        .get(format!("{root}/devone"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("get")
        .json()
        .await
        .expect("body");
    assert_eq!(
        still["requestId"], "devone",
        "B's delete left A's request alone"
    );

    // --- grant: only for an existing request, only once, verbatim ---------------
    assert_eq!(
        http.put(format!("{root}/nosuch/grant"))
            .header("Authorization", &a)
            .json(&grant)
            .send()
            .await
            .expect("grant")
            .status(),
        StatusCode::NOT_FOUND,
        "a grant needs a request"
    );
    let pending: Value = http
        .get(&root)
        .header("Authorization", &a)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("body");
    assert_eq!(
        pending["requests"].as_array().map(Vec::len),
        Some(1),
        "{pending}"
    );
    assert_eq!(
        http.put(format!("{root}/devone/grant"))
            .header("Authorization", &a)
            .json(&grant)
            .send()
            .await
            .expect("grant")
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.put(format!("{root}/devone/grant"))
            .header("Authorization", &a)
            .json(&grant)
            .send()
            .await
            .expect("regrant")
            .status(),
        StatusCode::CONFLICT,
        "a request is approved once"
    );
    let granted: Value = http
        .get(format!("{root}/devone"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("get")
        .json()
        .await
        .expect("body");
    assert_eq!(
        granted["grant"]["opaque"], "deadbeefcafe",
        "the grant comes back verbatim: {granted}"
    );
    let pending: Value = http
        .get(&root)
        .header("Authorization", &a)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("body");
    assert_eq!(
        pending["requests"].as_array().map(Vec::len),
        Some(0),
        "an approved request is no longer pending"
    );

    // --- what the server holds: the documents as posted, under the owner's directory
    let on_disk = files_under(store.path());
    assert!(
        on_disk.iter().any(|(path, text)| path.starts_with(OWNER_A)
            && path.ends_with("devone.json")
            && text.contains("deadbeefcafe")),
        "the grant is stored under owner A's directory: {on_disk:?}"
    );
    for (path, _) in &on_disk {
        assert!(
            !path.contains("..") && !path.contains("escape"),
            "no hostile id produced a file: {path}"
        );
    }

    // --- delete, and the per-owner cap -------------------------------------------
    let deleted = http
        .delete(format!("{root}/devone"))
        .header("Authorization", &a)
        .send()
        .await
        .expect("delete")
        .status();
    assert_eq!(deleted, StatusCode::NO_CONTENT);
    assert_eq!(
        http.get(format!("{root}/devone"))
            .header("Authorization", &a)
            .send()
            .await
            .expect("get")
            .status(),
        StatusCode::NOT_FOUND
    );
    for n in 0..32 {
        let status = http
            .post(&root)
            .header("Authorization", &a)
            .json(&request(&format!("fill{n}")))
            .send()
            .await
            .expect("fill")
            .status();
        assert_eq!(status, StatusCode::CREATED, "request {n} is within the cap");
    }
    let over = http
        .post(&root)
        .header("Authorization", &a)
        .json(&request("onetoomany"))
        .send()
        .await
        .expect("over")
        .status();
    assert_eq!(
        over,
        StatusCode::CONFLICT,
        "the 33rd pending request is refused"
    );
    let other_owner = http
        .post(&root)
        .header("Authorization", &b)
        .json(&request("fill0"))
        .send()
        .await
        .expect("b post")
        .status();
    assert_eq!(
        other_owner,
        StatusCode::CREATED,
        "the cap and the id space are per owner"
    );

    serving.abort();
    for handle in abort_handles.drain(..) {
        handle.abort();
    }
}
