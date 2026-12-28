// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whose pairings the limit of 5 waiting ones counts together
//! (`specs/Voice-Apps.md` § "Pairing and signed requests", step 2;
//! `specs/WebUI-PRD.md` WSIGN-AREQ5): those of one client address. Behind a
//! proxy listed in `webui.trusted-proxies` that is the address the proxy
//! appended to `X-Forwarded-For`. From anybody else the header counts for
//! nothing.
//!
//! No mocks: the shipped server and its dependencies on a real socket, with an
//! SQLite file. The test's client connects from a loopback address, as a proxy
//! on the hub's own host does, and sends the header such a proxy sends.

use std::net::IpAddr;
use std::time::Duration;

use ah_rest_server::voice_endpoints::MAX_WAITING_PER_SOURCE;
use ah_rest_server::webui_session::WebuiSessionConfig;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_voice_endpoint::{b64, random_bytes, request::sign, wire::PAIRINGS_PATH};
use reqwest::{Client, StatusCode};
use serde_json::json;

struct Hub {
    base: String,
    client: Client,
    serving: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Hub {
    /// A hub whose configuration lists `proxies` as its trusted ones.
    async fn trusting(proxies: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            database_path: dir.path().join("hub.sqlite").to_string_lossy().into_owned(),
            webui_session: WebuiSessionConfig {
                trusted_proxies: proxies
                    .iter()
                    .map(|proxy| proxy.parse::<IpAddr>().expect("a proxy address"))
                    .collect(),
                ..WebuiSessionConfig::default()
            },
            ..ServerConfig::default()
        };
        let (state, _workers) = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies")
            .into_state_with_abort_handles();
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
            serving,
            _dir: dir,
        }
    }

    /// A new device asks to pair, in a request with this `X-Forwarded-For`.
    async fn pair(&self, forwarded_for: &str) -> StatusCode {
        let signer = ProvenanceSigner::generate();
        let key = b64(&signer.verifying_key().to_bytes());
        let body = serde_json::to_vec(&json!({
            "deviceName": "kitchen-board",
            "publicKey": key,
            "surface": { "kind": "endpoint" },
            "nonce": b64(&random_bytes::<32>()),
        }))
        .expect("a JSON body");
        let signed = sign(
            &signer,
            &key,
            "POST",
            PAIRINGS_PATH,
            &body,
            chrono::Utc::now(),
        );
        let mut request = self
            .client
            .post(format!("{}{PAIRINGS_PATH}", self.base))
            .header("X-Forwarded-For", forwarded_for)
            .header("Content-Type", "application/json")
            .body(body);
        for (name, value) in signed.pairs() {
            request = request.header(name, value);
        }
        request.send().await.expect("send").status()
    }

    /// As many pairings as may wait from one address, the n-th in a request
    /// with the header `forwarded_for(n)`; then one more is refused.
    async fn fill(&self, forwarded_for: impl Fn(usize) -> String) {
        for n in 0..MAX_WAITING_PER_SOURCE {
            assert_eq!(
                self.pair(&forwarded_for(n)).await,
                StatusCode::CREATED,
                "pairing {n}"
            );
        }
        assert_eq!(
            self.pair(&forwarded_for(MAX_WAITING_PER_SOURCE)).await,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
}

#[tokio::test]
async fn devices_behind_the_hubs_proxy_have_a_limit_each() {
    let hub = Hub::trusting(&["127.0.0.1"]).await;
    hub.fill(|_| "192.0.2.1".to_string()).await;
    assert_eq!(hub.pair("192.0.2.2").await, StatusCode::CREATED);
    assert_eq!(hub.pair("2001:db8::1").await, StatusCode::CREATED);
    assert_eq!(hub.pair("192.0.2.1").await, StatusCode::TOO_MANY_REQUESTS);
}

/// What a client writes in the header comes before the proxy's own entry.
#[tokio::test]
async fn a_device_behind_the_proxy_cannot_choose_its_address() {
    let hub = Hub::trusting(&["127.0.0.1"]).await;
    hub.fill(|n| format!("198.51.100.{n}, 192.0.2.1")).await;
}

#[tokio::test]
async fn a_header_from_anybody_else_is_ignored() {
    // No proxy at all, and a proxy that is not where the request comes from.
    for proxies in [&[][..], &["192.0.2.9"][..]] {
        let hub = Hub::trusting(proxies).await;
        hub.fill(|n| format!("198.51.100.{n}")).await;
    }
}
