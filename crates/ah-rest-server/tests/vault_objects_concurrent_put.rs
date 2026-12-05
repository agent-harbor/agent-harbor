// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concurrent `PUT /api/v1/vault/objects/{id}` of one object on the blind
//! vault relay (`specs/Credential-Minting-and-Sync.md`, "Open Server Blind
//! Relay").
//!
//! On 2026-12-04 a production hub answered `500` (`ENOENT`) to a PUT that
//! arrived 0.18 ms after another PUT of the same object. Both wrote through one
//! fixed `<id>.json.tmp`: the first renamed the second's temporary into place,
//! and the second's rename found nothing. And with nothing between the version
//! check and the write, both could pass the check for the same version, so one
//! write silently replaced the other.
//!
//! Here rounds of concurrent PUTs, all establishing the same next version,
//! race on one object while readers GET it. Every PUT must be answered `200`
//! or `409`, never a `500`. Exactly one PUT per round may win, because the
//! version check and the write must be one step. Every GET must find the
//! object, and no temporary file may be left behind.
//!
//! Nothing is mocked: the real server (`Server::with_state`) over HTTP, the
//! real handler and its on-disk store. The one substitution is the storage
//! directory (`AH_VAULT_OBJECTS_DIR`, the handler's documented test override),
//! set once, since this binary runs this single test.

use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

const JWT_SECRET: &str = "vault-concurrent-put-secret-0123456789abcdef";
const OWNER: &str = "33333333-3333-3333-3333-333333333333";
const ROUNDS: i64 = 40;
const WRITERS_PER_ROUND: usize = 8;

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

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_puts_of_one_object_never_fail_and_one_wins_each_version() {
    let store = tempfile::tempdir().expect("relay store dir");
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

    let http = Client::builder()
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(0)
        .build()
        .expect("client");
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

    let auth = bearer(OWNER);
    let id = "acct_lim-claude-profile_16_browser-profile";
    let url = format!("{base}/api/v1/vault/objects/{id}");

    for version in 1..=ROUNDS {
        let puts: Vec<_> = (0..WRITERS_PER_ROUND)
            .map(|writer| {
                let (http, url, auth) = (http.clone(), url.clone(), auth.clone());
                tokio::spawn(async move {
                    let body = json!({
                        "ciphertext": format!("{version:04x}{writer:04x}"),
                        "version": version,
                        "baseVersion": version - 1,
                    });
                    let response = http
                        .put(&url)
                        .header("Authorization", auth)
                        .json(&body)
                        .send()
                        .await
                        .expect("the PUT is answered");
                    let status = response.status();
                    let text = response.text().await.unwrap_or_default();
                    (writer, status, text)
                })
            })
            .collect();
        // Readers race the writers once the object exists.
        let gets: Vec<_> = (0..if version > 1 { 4 } else { 0 })
            .map(|_| {
                let (http, url, auth) = (http.clone(), url.clone(), auth.clone());
                tokio::spawn(async move {
                    let response = http
                        .get(&url)
                        .header("Authorization", auth)
                        .send()
                        .await
                        .expect("the GET is answered");
                    let status = response.status();
                    (status, response.text().await.unwrap_or_default())
                })
            })
            .collect();

        let mut winners = Vec::new();
        for put in puts {
            let (writer, status, text) = put.await.expect("join");
            match status {
                StatusCode::OK => winners.push(writer),
                StatusCode::CONFLICT => {}
                other => panic!("round {version}: writer {writer} got {other}: {text}"),
            }
        }
        assert_eq!(
            winners.len(),
            1,
            "round {version}: exactly one PUT establishes version {version}, got {winners:?}"
        );
        for get in gets {
            let (status, text) = get.await.expect("join");
            assert_eq!(
                status,
                StatusCode::OK,
                "round {version}: a racing GET: {text}"
            );
        }

        // The stored object is the winner's.
        let stored: Value = http
            .get(&url)
            .header("Authorization", auth.clone())
            .send()
            .await
            .expect("GET")
            .json()
            .await
            .expect("json");
        assert_eq!(stored["version"], json!(version));
        assert_eq!(
            stored["ciphertext"],
            json!(format!("{version:04x}{:04x}", winners[0]))
        );
    }

    let leftovers: Vec<_> = walkdir(store.path())
        .into_iter()
        .filter(|name| !name.ends_with(".json") && !name.ends_with(".lock"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "nothing but objects and the lock remain: {leftovers:?}"
    );

    serving.abort();
    for handle in abort_handles.drain(..) {
        handle.abort();
    }
}

/// Every file name under `dir`, recursively.
fn walkdir(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walkdir(&path));
        } else {
            out.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    out
}
