// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a hub answers to an endpoint's signed requests
//! (`specs/Voice-Apps.md` § "Pairing and signed requests";
//! `specs/REST-Service/API.md` "Voice endpoints"):
//!
//! - the request that starts a pairing is signed as the key it sends, and a
//!   key that is already paired is answered with its endpoint id;
//! - a refusal is a `401` with one of five codes, and `not_paired` only when
//!   the hub holds nothing under the id that signed;
//! - what can be refused without a lookup is refused before one;
//! - a hub that cannot read a pinned key answers `500`.
//!
//! A real server on a real socket, and requests signed as an endpoint signs
//! them.
//!
//! # Mocks
//!
//! The server's state is built from `MockServerDependencies`, the in-memory
//! database and stand-in agents every REST integration test uses. The pairing
//! registry, its store and the routes are the shipped ones.

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, PinOutcome, VoiceEndpointRow, VoiceEndpointStore};
use ah_rest_server::voice_endpoints::{MAX_WAITING_PER_SOURCE, VoiceEndpoints};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_voice_endpoint::request::{HEADER_SIGNATURE, SignedHeaders, sign};
use ah_voice_endpoint::wire::{PAIRINGS_PATH, PairingStarted};
use ah_voice_endpoint::{b64, b64_fixed, code::pairing_code};
use chrono::Utc;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

const ENDPOINTS_PATH: &str = "/api/v1/voice/endpoints";
const ENDPOINT_NONCE: [u8; 32] = [7u8; 32];

fn public_key(key: &ProvenanceSigner) -> [u8; 32] {
    key.verifying_key().to_bytes()
}

/// The body of a request to pair `key`.
fn start_body(key: &ProvenanceSigner) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "deviceName": "kitchen-board",
        "publicKey": b64(&public_key(key)),
        "surface": { "kind": "endpoint" },
        "nonce": b64(&ENDPOINT_NONCE),
    }))
    .expect("a JSON body")
}

/// `body` signed as an endpoint signs its request to pair.
fn signed_start(key: &ProvenanceSigner, body: &[u8]) -> SignedHeaders {
    let id = b64(&public_key(key));
    sign(key, &id, "POST", PAIRINGS_PATH, body, Utc::now())
}

struct Hub {
    base: String,
    client: Client,
    db: Arc<Database>,
    serving: tokio::task::JoinHandle<()>,
    _config_dir: tempfile::TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Hub {
    async fn start() -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            database_path: ":memory:".to_string(),
            ..ServerConfig::default()
        };
        let config_dir = tempfile::tempdir().expect("config dir");
        let mut state = MockServerDependencies::new(config.clone())
            .await
            .expect("mock deps")
            .into_state();
        state.voice_endpoints = Arc::new(VoiceEndpoints::with_config_dir(
            config_dir.path().to_path_buf(),
        ));
        let db = state.db.clone();
        let server = Server::with_state(config, state).await.expect("server");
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
            db,
            serving,
            _config_dir: config_dir,
        }
    }

    async fn answer(&self, request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request.send().await.expect("send");
        let status = response.status();
        let text = response.text().await.expect("body");
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// An endpoint's request with these signature headers.
    async fn endpoint(
        &self,
        method: Method,
        path: &str,
        headers: &SignedHeaders,
        body: &[u8],
    ) -> (StatusCode, Value) {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .body(body.to_vec());
        for (name, value) in headers.pairs() {
            request = request.header(name, value);
        }
        self.answer(request).await
    }

    async fn post_start(&self, headers: &SignedHeaders, body: &[u8]) -> (StatusCode, Value) {
        self.endpoint(Method::POST, PAIRINGS_PATH, headers, body).await
    }

    /// `key` asks to pair, as it should.
    async fn pair(&self, key: &ProvenanceSigner) -> (StatusCode, Value) {
        let body = start_body(key);
        self.post_start(&signed_start(key, &body), &body).await
    }

    /// A GET of `path` signed by `key` as `id`.
    async fn get(&self, path: &str, key: &ProvenanceSigner, id: &str) -> (StatusCode, Value) {
        let headers = sign(key, id, "GET", path, b"", Utc::now());
        self.endpoint(Method::GET, path, &headers, b"").await
    }

    /// The user's own request, without a signature.
    async fn user(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let request = self.client.request(method, format!("{}{path}", self.base)).json(&body);
        self.answer(request).await
    }

    async fn waiting(&self) -> usize {
        let (status, body) = self.user(Method::GET, PAIRINGS_PATH, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["pairings"].as_array().expect("pairings").len()
    }

    /// The user types the code of the pairing `started` for `key`; the new
    /// endpoint's id.
    async fn confirm(&self, key: &ProvenanceSigner, started: Value) -> String {
        let started: PairingStarted = serde_json::from_value(started).expect("a started pairing");
        let hub_nonce = b64_fixed::<32>(&started.hub_nonce).expect("a 32-byte nonce");
        let code = pairing_code(
            &public_key(key),
            &ENDPOINT_NONCE,
            &hub_nonce,
            &started.pairing_id,
        );
        let (status, body) = self
            .user(
                Method::POST,
                &format!("{PAIRINGS_PATH}/{}/confirm", started.pairing_id),
                json!({ "code": code, "room": "kitchen" }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["endpoint"]["endpointId"].as_str().expect("an endpoint id").to_string()
    }

    /// Pair `key`; the path of its pairing and its endpoint id.
    async fn paired(&self, key: &ProvenanceSigner) -> (String, String) {
        let (status, started) = self.pair(key).await;
        assert_eq!(status, StatusCode::CREATED, "{started}");
        let pairing = started["pairingId"].as_str().expect("a pairing id").to_string();
        (pairing, self.confirm(key, started).await)
    }

    async fn unpair(&self, endpoint: &str) {
        let path = format!("{ENDPOINTS_PATH}/{endpoint}");
        let (status, body) = self.user(Method::DELETE, &path, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
}

/// A `401` that names `code`, with words for a person beside it.
#[track_caller]
fn assert_refused(what: &str, (status, body): (StatusCode, Value), code: &str) {
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{what}: {body}");
    assert_eq!(body["code"], code, "{what}: {body}");
    assert!(
        body["error"].as_str().is_some_and(|text| !text.is_empty()),
        "{what}: {body}"
    );
}

/// Every way to refuse the request that starts a pairing, the same for a new
/// key and for a paired one. None of them is `not_paired`.
#[tokio::test]
async fn a_refused_start_never_says_whether_the_key_is_paired() {
    let hub = Hub::start().await;
    let paired = ProvenanceSigner::generate();
    hub.paired(&paired).await;

    for (what, key) in [("new", ProvenanceSigner::generate()), ("paired", paired)] {
        let body = start_body(&key);
        let id = b64(&public_key(&key));

        let unsigned = hub
            .client
            .post(format!("{}{PAIRINGS_PATH}", hub.base))
            .header("Content-Type", "application/json")
            .body(body.clone());
        assert_refused(what, hub.answer(unsigned).await, "malformed");

        let no_signature = SignedHeaders {
            signature: "not a signature".to_string(),
            ..signed_start(&key, &body)
        };
        assert_refused(
            what,
            hub.post_start(&no_signature, &body).await,
            "malformed",
        );

        let old = Utc::now() - chrono::Duration::minutes(5);
        let stale = sign(&key, &id, "POST", PAIRINGS_PATH, &body, old);
        assert_refused(what, hub.post_start(&stale, &body).await, "stale");

        // Signed with the right key, as another id than that key.
        let other_id = sign(&key, "ep-1", "POST", PAIRINGS_PATH, &body, Utc::now());
        assert_refused(
            what,
            hub.post_start(&other_id, &body).await,
            "bad_signature",
        );

        // Whoever only knows the public key cannot sign as it.
        let stranger = ProvenanceSigner::generate();
        let forged = sign(&stranger, &id, "POST", PAIRINGS_PATH, &body, Utc::now());
        assert_refused(what, hub.post_start(&forged, &body).await, "bad_signature");

        // The signature covers the body.
        let signed = signed_start(&key, &body);
        let mut renamed: Value = serde_json::from_slice(&body).expect("the body");
        renamed["deviceName"] = json!("another-board");
        let renamed = serde_json::to_vec(&renamed).expect("a JSON body");
        assert_refused(
            what,
            hub.post_start(&signed, &renamed).await,
            "bad_signature",
        );
    }
    assert_eq!(hub.waiting().await, 0, "a refused request starts nothing");
}

/// An endpoint that missed its confirmation asks again, and goes on as
/// paired. It starts no pairing, so the limit on waiting ones does not hold it
/// back.
#[tokio::test]
async fn a_paired_key_is_answered_with_its_endpoint_id() {
    let hub = Hub::start().await;
    let key = ProvenanceSigner::generate();
    let (_, endpoint) = hub.paired(&key).await;

    for _ in 0..MAX_WAITING_PER_SOURCE {
        let (status, body) = hub.pair(&ProvenanceSigner::generate()).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let (status, body) = hub.pair(&ProvenanceSigner::generate()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");

    let (status, body) = hub.pair(&key).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "endpointId": endpoint }));
    assert_eq!(hub.waiting().await, MAX_WAITING_PER_SOURCE);

    // Once unpaired, the key is a new one.
    hub.unpair(&endpoint).await;
    let (status, body) = hub.pair(&key).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

/// A request to pair is answered once, whatever became of its key since.
#[tokio::test]
async fn a_start_is_answered_once() {
    let hub = Hub::start().await;
    let key = ProvenanceSigner::generate();
    let body = start_body(&key);

    let first = signed_start(&key, &body);
    let (status, started) = hub.post_start(&first, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    assert_refused("waiting", hub.post_start(&first, &body).await, "replayed");
    assert_eq!(hub.waiting().await, 1);

    let endpoint = hub.confirm(&key, started).await;
    assert_refused("paired", hub.post_start(&first, &body).await, "replayed");

    let second = signed_start(&key, &body);
    let (status, answer) = hub.post_start(&second, &body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_refused(
        "paired, again",
        hub.post_start(&second, &body).await,
        "replayed",
    );

    hub.unpair(&endpoint).await;
    assert_refused("unpaired", hub.post_start(&second, &body).await, "replayed");
    assert_eq!(hub.waiting().await, 0);
}

/// An endpoint asks about its pairing as the pairing, before and after it is
/// confirmed.
#[tokio::test]
async fn a_pairing_is_asked_about_under_its_own_id() {
    let hub = Hub::start().await;
    let key = ProvenanceSigner::generate();
    let (status, started) = hub.pair(&key).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let pairing = started["pairingId"].as_str().expect("a pairing id").to_string();
    let path = format!("{PAIRINGS_PATH}/{pairing}");

    let (status, body) = hub.get(&path, &key, &pairing).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({ "state": "pending" }))
    );
    let endpoint = hub.confirm(&key, started).await;
    let (status, body) = hub.get(&path, &key, &pairing).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "state": "paired", "endpointId": endpoint }));

    assert_refused(
        "as the endpoint",
        hub.get(&path, &key, &endpoint).await,
        "bad_signature",
    );
    let stranger = ProvenanceSigner::generate();
    assert_refused(
        "a stranger",
        hub.get(&path, &stranger, &pairing).await,
        "bad_signature",
    );
    let once = sign(&key, &pairing, "GET", &path, b"", Utc::now());
    let (status, body) = hub.endpoint(Method::GET, &path, &once, b"").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_refused(
        "again",
        hub.endpoint(Method::GET, &path, &once, b"").await,
        "replayed",
    );

    hub.unpair(&endpoint).await;
    assert_refused(
        "unpaired",
        hub.get(&path, &key, &pairing).await,
        "not_paired",
    );
}

/// On a paired endpoint's own routes `not_paired` is the answer for every id
/// the hub does not hold, and only for that.
#[tokio::test]
async fn only_an_id_the_hub_does_not_hold_is_not_paired() {
    let hub = Hub::start().await;
    let key = ProvenanceSigner::generate();
    let (_, endpoint) = hub.paired(&key).await;
    let path = format!("{ENDPOINTS_PATH}/{endpoint}/config");

    let (status, body) = hub.get(&path, &key, &endpoint).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stranger = ProvenanceSigner::generate();
    assert_refused(
        "a stranger",
        hub.get(&path, &stranger, &endpoint).await,
        "bad_signature",
    );

    hub.unpair(&endpoint).await;
    let unpaired = hub.get(&path, &key, &endpoint).await;
    let never = hub.get(&format!("{ENDPOINTS_PATH}/ep-1/config"), &key, "ep-1").await;
    assert_eq!(
        unpaired, never,
        "the hub does not say that it once held an id"
    );
    assert_refused("unpaired", unpaired, "not_paired");
    let unknown = format!("{PAIRINGS_PATH}/pair-1");
    assert_refused(
        "a pairing the hub forgot",
        hub.get(&unknown, &key, "pair-1").await,
        "not_paired",
    );
}

/// An unknown id is refused for its headers first, as a known one is.
#[tokio::test]
async fn headers_are_checked_before_the_id_is_looked_up() {
    let hub = Hub::start().await;
    let key = ProvenanceSigner::generate();
    let (pairing, endpoint) = hub.paired(&key).await;

    for (id, path) in [
        ("pair-1", format!("{PAIRINGS_PATH}/pair-1")),
        (&*pairing, format!("{PAIRINGS_PATH}/{pairing}")),
        ("ep-1", format!("{ENDPOINTS_PATH}/ep-1/config")),
        (&*endpoint, format!("{ENDPOINTS_PATH}/{endpoint}/config")),
    ] {
        let signed = sign(&key, id, "GET", &path, b"", Utc::now());
        let mut unsigned = hub.client.get(format!("{}{path}", hub.base));
        for (name, value) in signed.pairs() {
            if name != HEADER_SIGNATURE {
                unsigned = unsigned.header(name, value);
            }
        }
        assert_refused(id, hub.answer(unsigned).await, "malformed");

        let old = Utc::now() - chrono::Duration::minutes(5);
        let stale = sign(&key, id, "GET", &path, b"", old);
        assert_refused(
            id,
            hub.endpoint(Method::GET, &path, &stale, b"").await,
            "stale",
        );
        assert_refused(id, hub.get(&path, &key, "ep-2").await, "bad_signature");
    }
}

/// A fault on the hub does not make its endpoints pair again.
#[tokio::test]
async fn a_pinned_key_the_hub_cannot_read_is_its_own_fault() {
    let hub = Hub::start().await;
    let key = ProvenanceSigner::generate();
    let (_, endpoint) = hub.paired(&key).await;
    let store = VoiceEndpointStore::for_database(&hub.db);
    let row = store.by_id(&endpoint).await.expect("read").expect("the endpoint");
    let damaged = VoiceEndpointRow {
        endpoint_id: "ep-damaged".to_string(),
        public_key: "not a key".to_string(),
        ..row
    };
    assert_eq!(store.pin(&damaged).await.expect("pin"), PinOutcome::Pinned);

    let path = format!("{ENDPOINTS_PATH}/ep-damaged/config");
    let (status, body) = hub.get(&path, &key, "ep-damaged").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["code"], Value::Null, "{body}");
}
