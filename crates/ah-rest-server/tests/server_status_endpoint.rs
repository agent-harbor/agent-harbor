// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One-Click-Cloud-Launchers.md § Health Check & Operational Verification:
//! the public liveness probe `GET /api/v1/healthz` and the authenticated
//! detail endpoint `GET /api/v1/server/status`, over real HTTP against the
//! real router.
//!
//! Nothing is mocked. The hub state directory and the mount table are real
//! files under a temp directory (the production `/var/lib/ah` and PID 1's
//! `/proc/1/mountinfo` need root and a mounted data volume); the mount table
//! is injected through `ServerConfig::hub_mountinfo_path`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_rest_server::ServerConfig;
use ah_rest_server::bootstrap_token::BootstrapState;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::Value;

const API_KEY: &str = "status-test-shared-key";

struct Hub {
    harness: RestHarness,
    state_dir: PathBuf,
    mountinfo: PathBuf,
    _tmp: tempfile::TempDir,
}

async fn start_hub(mode: DeploymentMode) -> Hub {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("ah");
    let state = Arc::new(
        BootstrapState::open(&state_dir, tmp.path().join("run-ah-bootstrap")).expect("open state"),
    );
    let mountinfo = tmp.path().join("mountinfo");
    std::fs::write(&mountinfo, "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n").expect("mountinfo");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
        api_key: Some(API_KEY.to_string()),
        deployment_mode: mode,
        bootstrap_state: Some(state),
        hub_mountinfo_path: Some(mountinfo.clone()),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    Hub {
        harness,
        state_dir,
        mountinfo,
        _tmp: tmp,
    }
}

async fn get(hub: &Hub, path: &str, credential: bool) -> reqwest::Response {
    let mut request = reqwest::Client::new().get(format!("{}{}", hub.harness.rest_url, path));
    if credential {
        request = request.header(reqwest::header::AUTHORIZATION, format!("ApiKey {API_KEY}"));
    }
    request.send().await.expect("send")
}

fn keys(body: &Value) -> Vec<String> {
    let mut keys: Vec<String> = body.as_object().expect("a JSON object").keys().cloned().collect();
    keys.sort();
    keys
}

async fn status_body(hub: &Hub) -> Value {
    let response = get(hub, "/api/v1/server/status", true).await;
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.expect("status body")
}

fn mount_table_listing(path: &Path) -> String {
    format!(
        "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n41 22 8:2 / {} rw - ext4 /dev/sdb1 rw\n",
        path.display()
    )
}

#[tokio::test]
async fn healthz_is_public_and_carries_exactly_status_and_timestamp() {
    let hub = start_hub(DeploymentMode::SingleUser).await;
    // The versioned path is the real public probe. (The REST server mounts no
    // root-level `/healthz` outside the real-hosted front door, so none is
    // asserted here.)
    for path in ["/api/v1/healthz"] {
        let response = get(&hub, path, false).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{path} answers without credentials"
        );
        let body: Value = response.json().await.expect("health body");
        // Pinning the key set makes a later deployment fact on a public
        // probe fail here: anyone who can reach the port can read it.
        assert_eq!(keys(&body), ["status", "timestamp"], "{path} keys");
        assert_eq!(body["status"], "ok");
        assert!(
            body["timestamp"]
                .as_str()
                .is_some_and(|t| t.parse::<chrono::DateTime<chrono::Utc>>().is_ok())
        );
    }
}

#[tokio::test]
async fn server_status_requires_credentials() {
    let hub = start_hub(DeploymentMode::SingleUser).await;
    let response = get(&hub, "/api/v1/server/status", false).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let wrong = reqwest::Client::new()
        .get(format!("{}/api/v1/server/status", hub.harness.rest_url))
        .header(reqwest::header::AUTHORIZATION, "ApiKey not-the-key")
        .send()
        .await
        .expect("send");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn server_status_reports_the_four_fields_with_their_types() {
    let hub = start_hub(DeploymentMode::SingleUser).await;
    let body = status_body(&hub).await;
    assert_eq!(
        keys(&body),
        [
            "bootstrap_redeemed",
            "deployment_mode",
            "edition",
            "status",
            "storage_mounted"
        ]
    );
    assert_eq!(body["status"], "ok");
    assert_eq!(body["edition"], "oss");
    assert_eq!(body["deployment_mode"], "single-user");
    assert_eq!(body["bootstrap_redeemed"], false);
    assert_eq!(body["storage_mounted"], false);
}

#[tokio::test]
async fn bootstrap_redeemed_flips_when_the_marker_exists() {
    let hub = start_hub(DeploymentMode::SingleUser).await;
    assert_eq!(status_body(&hub).await["bootstrap_redeemed"], false);
    let marker = hub.state_dir.join("bootstrap/redeemed.marker");
    std::fs::create_dir_all(marker.parent().unwrap()).expect("bootstrap dir");
    std::fs::write(&marker, "").expect("marker");
    assert_eq!(status_body(&hub).await["bootstrap_redeemed"], true);
    std::fs::remove_file(&marker).expect("remove marker");
    assert_eq!(status_body(&hub).await["bootstrap_redeemed"], false);
}

#[tokio::test]
async fn storage_mounted_follows_the_mount_table() {
    let hub = start_hub(DeploymentMode::SingleUser).await;
    assert_eq!(
        status_body(&hub).await["storage_mounted"],
        false,
        "root fs only"
    );

    std::fs::create_dir_all(&hub.state_dir).expect("state dir");
    let resolved = hub.state_dir.canonicalize().expect("state dir exists");
    std::fs::write(&hub.mountinfo, mount_table_listing(&resolved)).expect("mountinfo");
    assert_eq!(
        status_body(&hub).await["storage_mounted"],
        true,
        "listed mount point"
    );

    // A neighbouring path that merely shares a prefix is not the state dir.
    let sibling = format!("{}x", resolved.display());
    std::fs::write(&hub.mountinfo, mount_table_listing(Path::new(&sibling))).expect("mountinfo");
    assert_eq!(status_body(&hub).await["storage_mounted"], false);

    // An unreadable mount table is "not verified as mounted", never a 500.
    std::fs::remove_file(&hub.mountinfo).expect("remove mountinfo");
    assert_eq!(status_body(&hub).await["storage_mounted"], false);
}

#[tokio::test]
async fn openapi_lists_both_health_operations() {
    let hub = start_hub(DeploymentMode::SingleUser).await;
    let document: Value =
        get(&hub, "/api/v1/openapi.json", false).await.json().await.expect("openapi");
    for path in ["/api/v1/healthz", "/api/v1/server/status"] {
        assert!(
            document["paths"][path]["get"].is_object(),
            "{path} is documented"
        );
    }
    assert!(document["components"]["schemas"]["ServerStatusResponse"].is_object());
}
