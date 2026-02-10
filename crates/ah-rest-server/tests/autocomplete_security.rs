// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Security regression tests for repository autocomplete.
//!
//! The REST server must never enumerate its own host filesystem or `$PATH`
//! executables based on untrusted client input. Those completion modes are only
//! safe in local, single-user deployments (handled by the TUI local backend).

use std::net::TcpListener;
use std::time::Duration;

use ah_rest_api_contract::AutocompleteResponse;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;

async fn spawn_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn autocomplete_paths_does_not_expose_server_filesystem() {
    let (base_url, handle) = spawn_server().await;
    let client = Client::new();

    // Try a couple of high-signal sensitive directories that should never be
    // enumerable via the REST API.
    for q in ["/etc/", "~/.ssh/"] {
        let mut url =
            reqwest::Url::parse(&format!("{}/api/v1/repositories/1/autocomplete", base_url))
                .expect("url");
        url.query_pairs_mut()
            .append_pair("q", q)
            .append_pair("types", "paths")
            .append_pair("limit", "50");

        let resp = client.get(url).send().await.expect("request");
        assert!(
            resp.status().is_success(),
            "unexpected status: {}",
            resp.status()
        );
        let body: AutocompleteResponse = resp.json().await.expect("json");

        assert!(
            body.paths.is_some(),
            "expected `paths` field to be present when requested"
        );
        assert!(
            body.paths.unwrap().is_empty(),
            "REST server must not enumerate host filesystem entries"
        );
    }

    handle.abort();
}

#[tokio::test]
async fn autocomplete_commands_does_not_expose_server_path_executables() {
    let (base_url, handle) = spawn_server().await;
    let client = Client::new();

    // If the server enumerated its `$PATH`, this would commonly yield results
    // like `git`, `grep`, `go`, etc. We require an empty response.
    let mut url = reqwest::Url::parse(&format!("{}/api/v1/repositories/1/autocomplete", base_url))
        .expect("url");
    url.query_pairs_mut()
        .append_pair("q", "g")
        .append_pair("types", "commands")
        .append_pair("limit", "50");

    let resp = client.get(url).send().await.expect("request");
    assert!(
        resp.status().is_success(),
        "unexpected status: {}",
        resp.status()
    );
    let body: AutocompleteResponse = resp.json().await.expect("json");

    assert!(
        body.commands.is_some(),
        "expected `commands` field to be present when requested"
    );
    assert!(
        body.commands.unwrap().is_empty(),
        "REST server must not enumerate `$PATH` executables"
    );

    handle.abort();
}
