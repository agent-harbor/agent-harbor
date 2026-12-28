// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which servers serve the voice endpoint routes (`specs/Voice-Apps.md`
//! § "Pairing and signed requests"; `specs/REST-Service/API.md` "Voice
//! endpoints"): only one whose configuration makes it a single-user hub. Any
//! other answers `404` on every one of them, and so does a server whose
//! configuration leaves the question open: no `deployment_mode`, and a
//! database that does not settle it.
//!
//! A real server on a real socket. Each configuration is read from a real
//! TOML file, as `ah-rest-server --config` reads it.
//!
//! # Mocks
//!
//! The server's state is built from `MockServerDependencies`, the in-memory
//! database and stand-in agents every REST integration test uses. That lets a
//! configuration name a PostgreSQL database without one running: these routes
//! are decided from the configuration alone. The pairing registry, its store
//! and the routes are the shipped ones.

use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::voice_endpoints::VoiceEndpoints;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_voice_endpoint::request::sign;
use ah_voice_endpoint::wire::{PAIRINGS_PATH, PairingStarted};
use ah_voice_endpoint::{b64, b64_fixed, code::pairing_code};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

const SECRET: &str = "voice-endpoints-single-user-test-secret-do-not-use";
const ORG: &str = "123e4567-e89b-12d3-a456-426614174000";
const ENDPOINTS_PATH: &str = "/api/v1/voice/endpoints";
const POSTGRES: &str = "postgres://hub@127.0.0.1:1/hub";

/// Every route of the group: the endpoint's own two, then the user's.
fn routes() -> Vec<(Method, String)> {
    vec![
        (Method::POST, PAIRINGS_PATH.to_string()),
        (Method::GET, format!("{PAIRINGS_PATH}/pair-1")),
        (Method::GET, PAIRINGS_PATH.to_string()),
        (Method::POST, format!("{PAIRINGS_PATH}/pair-1/confirm")),
        (Method::DELETE, format!("{PAIRINGS_PATH}/pair-1")),
        (Method::GET, ENDPOINTS_PATH.to_string()),
        (Method::PATCH, format!("{ENDPOINTS_PATH}/ep-1")),
        (Method::DELETE, format!("{ENDPOINTS_PATH}/ep-1")),
        // A paired endpoint's own routes, exempt from user authentication.
        (Method::POST, format!("{ENDPOINTS_PATH}/ep-1/heartbeat")),
        (Method::POST, format!("{ENDPOINTS_PATH}/ep-1/segments")),
        (Method::GET, format!("{ENDPOINTS_PATH}/ep-1/config")),
    ]
}

/// The configuration a server reads from a file holding `toml`.
fn configured(toml: &str) -> ServerConfig {
    let dir = tempfile::tempdir().expect("config dir");
    let file = dir.path().join("server.toml");
    std::fs::write(&file, toml).expect("write the config file");
    ServerConfig::default()
        .load_toml_file(file.to_str().expect("a UTF-8 path"))
        .expect("the config file loads")
}

struct Hub {
    base: String,
    client: Client,
    /// An organization owner's token, for a server that authenticates.
    token: Option<String>,
    serving: tokio::task::JoinHandle<()>,
    _config_dir: tempfile::TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Hub {
    /// A server whose handlers see `config`.
    async fn start(config: ServerConfig) -> Self {
        let token = config.jwt_secret.as_ref().map(|secret| {
            let claims = json!({
                "sub": "alice",
                "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
                "org_id": ORG,
                "roles": ["owner"],
            });
            let key = EncodingKey::from_secret(secret.as_bytes());
            encode(&Header::default(), &claims, &key).expect("encode JWT")
        });
        let config_dir = tempfile::tempdir().expect("config dir");
        // The database is the in-memory one whatever `config` names, so the
        // server's own start-up is told so; the handlers read the state's.
        let serving = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            database_path: ":memory:".to_string(),
            ..config.clone()
        };
        let mut state = MockServerDependencies::new(config).await.expect("mock deps").into_state();
        state.voice_endpoints = Arc::new(VoiceEndpoints::with_config_dir(
            config_dir.path().to_path_buf(),
        ));
        let server = Server::with_state(serving, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            bound.serve().await.expect("serve");
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .build()
            .expect("HTTP client");
        Self {
            base,
            client,
            token,
            serving,
            _config_dir: config_dir,
        }
    }

    async fn send(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let mut request = self.client.request(method, format!("{}{path}", self.base)).json(&body);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.expect("send");
        let status = response.status();
        let text = response.text().await.expect("body");
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Every route answers that this server does not serve it.
    async fn assert_serves_none(&self, what: &str) {
        for (method, path) in routes() {
            let (status, body) = self.send(method.clone(), &path, json!({})).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{what}: {method} {path}: {body}"
            );
            // Not the `404` of an unknown pairing or endpoint.
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|e| e.starts_with("voice endpoints are not served here")),
                "{what}: {method} {path}: {body}"
            );
        }
    }

    /// A new device starts a pairing; its id and the code both sides derive.
    async fn start_pairing(&self) -> (String, String) {
        let signer = ProvenanceSigner::generate();
        let key = signer.verifying_key().to_bytes();
        let nonce = [7u8; 32];
        let body = serde_json::to_vec(&json!({
            "deviceName": "kitchen-board",
            "publicKey": b64(&key),
            "surface": { "kind": "endpoint" },
            "nonce": b64(&nonce),
        }))
        .expect("a JSON body");
        let now = chrono::Utc::now();
        let signed = sign(&signer, &b64(&key), "POST", PAIRINGS_PATH, &body, now);
        let mut request = self
            .client
            .post(format!("{}{PAIRINGS_PATH}", self.base))
            .header("Content-Type", "application/json")
            .body(body);
        for (name, value) in signed.pairs() {
            request = request.header(name, value);
        }
        let response = request.send().await.expect("send");
        assert_eq!(response.status(), StatusCode::CREATED);
        let started: PairingStarted = response.json().await.expect("a started pairing");
        let hub_nonce = b64_fixed::<32>(&started.hub_nonce).expect("a 32-byte nonce");
        let code = pairing_code(&key, &nonce, &hub_nonce, &started.pairing_id);
        (started.pairing_id, code)
    }
}

/// The user's side on a single-user hub: list, confirm, registry, room,
/// unpair, cancel.
#[tokio::test]
async fn a_single_user_hub_serves_the_routes() {
    let hub = Hub::start(ServerConfig::default()).await;

    let (id, code) = hub.start_pairing().await;
    let (status, body) = hub.send(Method::GET, PAIRINGS_PATH, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pairings"][0]["pairingId"], id, "{body}");

    let (status, body) = hub
        .send(
            Method::POST,
            &format!("{PAIRINGS_PATH}/{id}/confirm"),
            json!({ "code": code, "room": "kitchen" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let endpoint = body["endpoint"]["endpointId"].as_str().expect("an endpoint id").to_string();

    let (status, body) = hub.send(Method::GET, ENDPOINTS_PATH, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["endpoints"][0]["endpointId"], endpoint, "{body}");

    let path = format!("{ENDPOINTS_PATH}/{endpoint}");
    let (status, body) = hub.send(Method::PATCH, &path, json!({ "room": "study" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["endpoint"]["room"], "study", "{body}");
    let (status, body) = hub.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (id, _) = hub.start_pairing().await;
    let (status, body) =
        hub.send(Method::DELETE, &format!("{PAIRINGS_PATH}/{id}"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

/// A server told that it is a single-user hub is one on any database.
#[tokio::test]
async fn a_stated_single_user_hub_serves_the_routes_on_any_database() {
    let hubs = [
        (
            "single_user, SQLite",
            configured("[server]\ndeployment_mode = \"single_user\"\n"),
        ),
        (
            "single-user, PostgreSQL",
            configured(&format!(
                "[server]\ndeployment_mode = \"single-user\"\ndatabase_path = \"{POSTGRES}\"\n"
            )),
        ),
        (
            "single-owner PostgreSQL",
            ServerConfig::default().with_single_owner_postgres(POSTGRES).expect("selected"),
        ),
    ];
    for (what, config) in hubs {
        let hub = Hub::start(config).await;
        for path in [PAIRINGS_PATH, ENDPOINTS_PATH] {
            let (status, body) = hub.send(Method::GET, path, json!({})).await;
            assert_eq!(status, StatusCode::OK, "{what}: {path}: {body}");
        }
    }
}

#[tokio::test]
async fn a_multi_tenant_server_serves_none_of_the_routes() {
    let config = ServerConfig {
        jwt_secret: Some(SECRET.to_string()),
        ..configured("[server]\ndeployment_mode = \"multi_tenant\"\n")
    };
    Hub::start(config).await.assert_serves_none("multi_tenant").await;
}

/// With no `deployment_mode`, only an SQLite database makes a single-user
/// hub.
#[tokio::test]
async fn a_missing_deployment_mode_serves_the_routes_on_sqlite_only() {
    // As `ah-rest-server --database <url>` builds it: the default mode beside
    // another database.
    let on = |database: &str| ServerConfig {
        database_path: database.to_string(),
        ..ServerConfig::default()
    };
    for database in [POSTGRES, "mysql://hub@127.0.0.1:1/hub"] {
        Hub::start(on(database)).await.assert_serves_none(database).await;
    }
    for database in [
        ":memory:",
        "/var/lib/hub/state.db",
        "sqlite:/var/lib/hub/state.db",
    ] {
        let hub = Hub::start(on(database)).await;
        let (status, body) = hub.send(Method::GET, PAIRINGS_PATH, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{database}: {body}");
    }
}

/// The refusal carries a code for the caller and says what to configure.
#[tokio::test]
async fn the_refusal_names_its_reason() {
    let config = ServerConfig {
        jwt_secret: Some(SECRET.to_string()),
        ..configured("[server]\ndeployment_mode = \"multi_tenant\"\n")
    };
    let hub = Hub::start(config).await;
    let (_, body) = hub.send(Method::GET, PAIRINGS_PATH, json!({})).await;
    assert_eq!(body["code"], "voice_endpoints_not_served", "{body}");
    assert!(
        body["error"].as_str().is_some_and(|e| e.contains("single-user hub")),
        "{body}"
    );
}
