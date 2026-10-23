// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX11 (live-handler) verification: the LIVE `POST /api/v1/plugin/{enable,
//! disable}` handlers persist enablement to the durable org `extras` config
//! fragment and regenerate the host-file projection FROM configuration — not
//! just the ephemeral in-memory registry.
//!
//! `verify_plugin_enable_disable_persists_to_fragment` drives the REAL handlers
//! over HTTP against a mock server whose `AppState.db` is registered at startup:
//!
//! - `enable` writes `extensions.<name>.enabled = true` into the org's `extras`
//!   fragment (asserted via `ConfigFragmentsStore`) and projects it into the host
//!   enablement file;
//! - `disable` writes `extensions.<name>.enabled = false` and reprojects (the plugin
//!   drops out of the host file);
//! - after a simulated restart that empties the in-memory registry, a fresh
//!   `enable` of a DIFFERENT plugin regenerates the host file FROM configuration
//!   and the earlier plugin is STILL present — it survived the restart purely via
//!   the durable fragment, surfaced through the LIVE handler.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_extensions as ah_extras;

use ah_local_db::{ConfigFragmentsStore, FragmentScope};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use serde::Deserialize;
use tokio::task::JoinHandle;

const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;
const FOREIGN_ORG: &str = "11111111-1111-1111-1111-111111111111";

/// The on-disk shape the supervised host reads.
#[derive(Debug, Deserialize, Default)]
struct EnablementFile {
    tenants: BTreeMap<String, Vec<String>>,
}

fn read_host_file(path: &Path) -> EnablementFile {
    serde_json::from_slice(&std::fs::read(path).expect("read host enablement file"))
        .expect("parse host enablement file")
}

async fn spawn_mock_server() -> (String, JoinHandle<()>, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    wait_for_health(&bind).await;
    (bind, handle, state_for_test)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn post_enable(base: &str, plugin: &str) -> reqwest::StatusCode {
    post(base, "enable", plugin).await
}

async fn post_disable(base: &str, plugin: &str) -> reqwest::StatusCode {
    post(base, "disable", plugin).await
}

async fn post(base: &str, action: &str, plugin: &str) -> reqwest::StatusCode {
    post_for_org(base, action, ORG, plugin).await
}

async fn post_for_org(base: &str, action: &str, org: &str, plugin: &str) -> reqwest::StatusCode {
    Client::new()
        .post(format!("{base}/api/v1/plugin/{action}"))
        .json(&serde_json::json!({ "tenant": org, "plugin": plugin }))
        .send()
        .await
        .expect("plugin request")
        .status()
}

/// Read `extensions.<plugin>.enabled` from the org's `extensions` fragment.
async fn fragment_enabled(state: &AppState, plugin: &str) -> Option<bool> {
    let store = ConfigFragmentsStore::new(state.db.pool());
    let fragment = store
        .get_fragment(
            ORG,
            FragmentScope::Org,
            "",
            ah_extras::fragment::FRAGMENT_NAME,
        )
        .await
        .expect("read extras fragment")?;
    fragment
        .document
        .get("extensions")
        .and_then(|e| e.get(plugin))
        .and_then(|p| p.get("enabled"))
        .and_then(|v| v.as_bool())
}

#[tokio::test]
async fn verify_plugin_enable_disable_persists_to_fragment() {
    // Point the host enablement file at a temp path and turn the framework on so
    // the endpoints are live (both are process-global; nextest isolates them).
    let host_file: PathBuf =
        std::env::temp_dir().join(format!("ah-ex11-live-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&host_file);
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &host_file);
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");

    let (base, _handle, state) = spawn_mock_server().await;

    assert_eq!(
        post_for_org(&base, "enable", FOREIGN_ORG, "foreign").await,
        reqwest::StatusCode::FORBIDDEN,
        "payload tenant must never override authenticated request org"
    );

    // ENABLE — persists `extensions.beacon.enabled = true` into the fragment and
    // projects it into the host file.
    assert_eq!(post_enable(&base, "beacon").await, reqwest::StatusCode::OK);
    assert_eq!(
        fragment_enabled(&state, "beacon").await,
        Some(true),
        "enable must persist extensions.beacon.enabled = true into the org extras fragment"
    );
    let after_enable = read_host_file(&host_file);
    assert_eq!(
        after_enable.tenants.get(ORG).map(Vec::as_slice),
        Some(["beacon".to_string()].as_slice()),
        "the enabled plugin is projected into the host file"
    );

    // DISABLE — persists `extensions.beacon.enabled = false` and reprojects (beacon
    // drops out of the host file).
    assert_eq!(post_disable(&base, "beacon").await, reqwest::StatusCode::OK);
    assert_eq!(
        fragment_enabled(&state, "beacon").await,
        Some(false),
        "disable must persist extensions.beacon.enabled = false into the fragment"
    );
    let after_disable = read_host_file(&host_file);
    assert!(
        after_disable.tenants.get(ORG).map(|v| v.is_empty()).unwrap_or(true),
        "the disabled plugin must drop out of the host-file projection, got: {after_disable:?}"
    );

    // Re-enable beacon, then SIMULATE A RESTART: clear the ephemeral in-memory
    // registry and empty the host file (the OLD behavior lost enablement here).
    assert_eq!(post_enable(&base, "beacon").await, reqwest::StatusCode::OK);
    ah_rest_server::plugin_tenancy::reset().expect("reset in-memory registry + empty host file");
    let after_restart = read_host_file(&host_file);
    assert!(
        after_restart.tenants.is_empty(),
        "the in-memory registry alone carries nothing across a restart"
    );

    // A fresh enable of a DIFFERENT plugin regenerates the host file FROM
    // configuration: beacon (persisted in the fragment) is STILL there — it
    // survived the restart via the durable fragment, surfaced through the LIVE
    // handler — alongside the newly enabled beacon2.
    assert_eq!(post_enable(&base, "beacon2").await, reqwest::StatusCode::OK);
    let rehydrated = read_host_file(&host_file);
    let plugins = rehydrated.tenants.get(ORG).cloned().unwrap_or_default();
    assert!(
        plugins.contains(&"beacon".to_string()),
        "beacon must survive the restart via the durable fragment (config projection), got: {plugins:?}"
    );
    assert!(
        plugins.contains(&"beacon2".to_string()),
        "beacon2 must be enabled after the restart, got: {plugins:?}"
    );

    let _ = std::fs::remove_file(&host_file);
}
