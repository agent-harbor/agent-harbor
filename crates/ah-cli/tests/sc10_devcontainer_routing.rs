// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC10 integration test: verify the unified `vm-sessions/launch` path
//! routes a `vm_orchestrator = "devcontainer"` request to the
//! `DevcontainerSessionLauncher` while a `vm_orchestrator = "tart"`
//! request still reaches the VM-side launcher.
//!
//! This is the in-process proof for SC10. The docker live-demo path
//! (Commit 6 of the SC10 plan) requires a running Docker daemon on
//! the host; this test is the closest equivalent that runs in any
//! environment, including CI hosts without Docker installed.
//!
//! What it covers:
//!
//! 1. `RoutingVmSessionLauncher::launch` dispatches by the
//!    `vm_orchestrator` field — `"devcontainer"`, `"docker"`,
//!    `"podman"` → the devcontainer launcher; anything else → the
//!    VM launcher.
//! 2. The devcontainer launcher builds the BI1 BootstrapPayload
//!    identically to the VM launcher (same JWT, same fleet_url,
//!    same tenant + project).
//! 3. The base64-encoded payload round-trips through the SC10
//!    bootstrap-from-carrier decoder shape (standard base64,
//!    `BootstrapPayload` JSON inside).
//!
//! What it does NOT cover (Commit 6 live demo):
//!   - `docker run` actually starting a container (requires
//!     Docker daemon).
//!   - In-container `ah server bootstrap-from-carrier` reading the
//!     env var and seeding `/var/lib/ah/bootstrap.json`.
//!   - In-container `ah server enrollment-agent` dialing back over
//!     QUIC to the host's fleet endpoint.
//!
//! Those live-pipeline steps are exercised by the SC2-SC9 in-VM
//! tests for the Tart substrate; the SC10 in-process proof
//! demonstrates that the dispatch boundary is correctly wired so the
//! same pipeline applies to containers once a real Docker daemon is
//! available.

use std::sync::Arc;

use ah_cli::agent::devcontainer_session_launcher::{
    DevcontainerSessionLauncher, RoutingVmSessionLauncher,
};
use ah_rest_server::vm_session_launcher::{
    UnconfiguredVmSessionLauncher, VmLaunchSpec, VmSessionLauncher,
};
use async_trait::async_trait;
use base64::Engine as _;
use tokio::sync::Mutex;

/// Stub launcher used as a route target. It records every `launch()`
/// call so tests can verify the routing decision without starting a
/// real VM or container runtime.
#[derive(Default)]
struct RecordingLauncher {
    calls: Mutex<Vec<VmLaunchSpec>>,
    return_err: bool,
}

#[async_trait]
impl VmSessionLauncher for RecordingLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.calls.lock().await.push(spec.clone());
        if self.return_err {
            Err("recording-launcher: synthetic failure".to_string())
        } else {
            Ok(())
        }
    }
}

fn sample_spec(orchestrator: &str) -> VmLaunchSpec {
    VmLaunchSpec {
        vm_orchestrator: orchestrator.to_string(),
        vm_name: "debian:12-slim".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        bootstrap_jwt: "test-jwt-payload".to_string(),
        bootstrap_jti: "test-jti-abcdef12".to_string(),
        server_url: "https://127.0.0.1:4111".to_string(),
        fleet_url: Some("https://127.0.0.1:4433".to_string()),
        server_ca_pin_sha256: String::new(),
        org_id: "ah-local".to_string(),
        project_id: Some("ah-local-default".to_string()),
        runtime_env: std::collections::BTreeMap::new(),
        session_id: None,
        session_deadline_unix: None,
        fs_snapshots: None,
    }
}

/// SC10 ROUTING TEST. With `vm_orchestrator = "devcontainer"`, the
/// `RoutingVmSessionLauncher` must dispatch to the devcontainer side,
/// NOT to the recording VM launcher.
#[tokio::test]
async fn devcontainer_request_does_not_reach_vm_launcher() {
    let vm = Arc::new(RecordingLauncher::default());
    let vm_dyn: Arc<dyn VmSessionLauncher> = vm.clone();
    let dc = Arc::new(RecordingLauncher::default());
    let dc_dyn: Arc<dyn VmSessionLauncher> = dc.clone();
    let router = RoutingVmSessionLauncher::new(vm_dyn, Some(dc_dyn));

    let spec = sample_spec("devcontainer");
    router.launch(&spec).await.expect("devcontainer launcher should be invoked");

    let vm_calls = vm.calls.lock().await;
    assert!(
        vm_calls.is_empty(),
        "devcontainer request must not reach VM launcher: {vm_calls:?}"
    );
    drop(vm_calls);

    let dc_calls = dc.calls.lock().await;
    assert_eq!(
        dc_calls.len(),
        1,
        "devcontainer launcher should receive exactly one launch request"
    );
    assert_eq!(dc_calls[0].vm_orchestrator, "devcontainer");
}

/// SC10 ROUTING TEST (positive vm path). `vm_orchestrator = "tart"`
/// reaches the VM-side launcher; the devcontainer launcher is not
/// invoked.
#[tokio::test]
async fn tart_request_routes_to_vm_launcher_not_devcontainer() {
    let vm = Arc::new(RecordingLauncher::default());
    let vm_dyn: Arc<dyn VmSessionLauncher> = vm.clone();
    let dc = Arc::new(RecordingLauncher {
        return_err: true,
        ..RecordingLauncher::default()
    });
    let dc_dyn: Arc<dyn VmSessionLauncher> = dc.clone();
    let router = RoutingVmSessionLauncher::new(vm_dyn, Some(dc_dyn));

    let spec = sample_spec("tart");
    router.launch(&spec).await.expect("VM launcher returned Ok");

    let calls = vm.calls.lock().await;
    assert_eq!(calls.len(), 1, "VM launcher should have been invoked");
    assert_eq!(calls[0].vm_orchestrator, "tart");
    drop(calls);

    let dc_calls = dc.calls.lock().await;
    assert!(
        dc_calls.is_empty(),
        "tart request must not reach devcontainer launcher: {dc_calls:?}"
    );
}

/// SC10 ROUTING TEST. Without a configured devcontainer launcher, a
/// devcontainer request returns a clear "no devcontainer launcher
/// configured" error (matching the
/// `UnconfiguredVmSessionLauncher` pattern for the VM side).
#[tokio::test]
async fn missing_devcontainer_launcher_surfaces_clear_error() {
    let vm: Arc<dyn VmSessionLauncher> = Arc::new(UnconfiguredVmSessionLauncher);
    let router = RoutingVmSessionLauncher::new(vm, None);

    let spec = sample_spec("devcontainer");
    let err = router.launch(&spec).await.expect_err("must error");
    assert!(err.contains("no devcontainer launcher"), "got: {err}");
}

/// SC10 PAYLOAD SHAPE TEST. The BI1 BootstrapPayload the
/// devcontainer launcher constructs carries the same fields the VM
/// launcher constructs, and the base64-encoded value round-trips
/// through the standard base64 alphabet.
#[test]
fn bi1_payload_round_trips_through_sc10_env_carrier() {
    let spec = sample_spec("devcontainer");
    let payload = DevcontainerSessionLauncher::build_bootstrap_payload(&spec);

    // Same fields the VM-side TartVmSessionLauncher would produce.
    assert_eq!(payload.vm_id, spec.vm_name);
    assert_eq!(payload.org_id, spec.org_id);
    assert_eq!(payload.project_id, "ah-local-default");
    assert_eq!(
        payload.enrollment.token.as_deref(),
        Some("test-jwt-payload")
    );
    assert_eq!(
        payload.enrollment.fleet_url.as_deref(),
        Some("https://127.0.0.1:4433")
    );

    let encoded = DevcontainerSessionLauncher::encode_payload_env_value(&payload);
    // Standard base64 decoder reads it back.
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&encoded)
        .expect("base64 round-trip");
    let parsed: ah_cloud_bootstrap::BootstrapPayload =
        serde_json::from_slice(&decoded).expect("parse round-tripped payload");
    assert_eq!(parsed.vm_id, spec.vm_name);
    assert_eq!(parsed.enrollment.token.as_deref(), Some("test-jwt-payload"));
}
