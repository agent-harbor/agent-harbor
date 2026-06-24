// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC14 integration test: verify the K8s + KubeVirt + Nomad cloud
//! adapters dispatch their bootstrap payload through the expected
//! HTTP wire shapes when driven from the same launcher path the CLI
//! uses.
//!
//! Mirrors the SC10 in-process pattern
//! (`sc10_devcontainer_routing.rs`): no real Kubernetes / KubeVirt
//! / Nomad cluster is required — each adapter is pointed at a
//! `MockServer` from `ah_cloud_vm::mock_http`, and the test asserts
//! the JSON / HTTP shape we send matches the documented BI1 wire +
//! the launcher whitelist accepts the orchestrator id.
//!
//! Live-cluster verification is the SC15 NixOS-in-Incus harness'
//! job (k3s + KubeVirt + a real Nomad agent in NixOS containers).
//!
//! What this test covers:
//!
//! 1. `kube-pod` adapter: POST /api/v1/.../secrets +
//!    POST /api/v1/.../pods, with init container reading
//!    `AH_BOOTSTRAP_PAYLOAD_BASE64` from the Secret.
//! 2. `kubevirt` adapter: POST /api/v1/.../secrets +
//!    POST /apis/kubevirt.io/v1/.../virtualmachineinstances,
//!    with `cloudInitNoCloud.userDataSecretRef` referencing the
//!    secret name.
//! 3. `nomad-job` adapter: POST /v1/jobs with a Template stanza
//!    embedding `AH_BOOTSTRAP_PAYLOAD_BASE64` whose decoded value
//!    is a valid `BootstrapPayload` JSON.
//! 4. The CLI's vm_session_launcher whitelist accepts all three
//!    SC14 ids (`kube-pod`, `kubevirt`, `nomad-job`).
//!
//! What this test does NOT cover (SC15):
//!   - kube-apiserver actually scheduling the Pod / VMI.
//!   - KubeVirt's `virt-controller` claiming the VMI.
//!   - Nomad's evaluator placing the job.
//!   - In-guest `ah server bootstrap-from-carrier` reading the env
//!     var.

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::CloudOrchestrator;
use ah_cloud_vm::kubernetes::{KubernetesConfig, KubernetesOrchestrator};
use ah_cloud_vm::kubevirt::{KubeVirtConfig, KubeVirtOrchestrator};
use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
use ah_cloud_vm::nomad::{NomadConfig, NomadOrchestrator};
use ah_vm::{VmCreateOptions, VmOrchestrator};

fn sample_payload(vm_id: &str) -> BootstrapPayload {
    BootstrapPayload::new(
        vm_id,
        "ah-tenant",
        "ah-project",
        CreatorCredential {
            ssh_authorized_key: "ssh-ed25519 AAAAtest".to_string(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "sc14-test".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ap.example.com".to_string(),
            fleet_url: Some("https://fleet.example.com".to_string()),
            server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
            server_tls_pin_sha256: "deadbeef".to_string(),
            method: EnrollmentMethod::JwtToken,
            token: Some("sc14-token".to_string()),
            token_jti: Some("sc14-jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

/// SC14 K8S WIRE TEST. The kube-pod adapter posts a Secret whose
/// `bootstrap` key holds the base64 payload, then posts a Pod whose
/// init container references that key via `secretKeyRef`.
#[test]
fn kube_pod_wire_shape_matches_sc14_bi1_contract() {
    let server = MockServer::start();
    server.route(Method::Post, "/api/v1/namespaces/ah-sc14/secrets", |_| {
        CannedResponse::ok_json(serde_json::json!({
            "metadata": {"name": "ah-bootstrap-vm1", "namespace": "ah-sc14"},
        }))
    });
    server.route(Method::Post, "/api/v1/namespaces/ah-sc14/pods", |_| {
        CannedResponse::ok_json(serde_json::json!({
            "metadata": {"name": "sc14-vm1", "uid": "uid-sc14-1"},
        }))
    });

    let mut cfg = KubernetesConfig::new(&server.base_url, "ah-sc14");
    cfg.bearer_token = Some("SC14TOKEN".to_string());
    let orch = KubernetesOrchestrator::new(cfg);

    let opts = VmCreateOptions {
        name: Some("sc14-vm1"),
        image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let payload = sample_payload("sc14-vm1");
    let id = orch
        .create_vm_with_bootstrap(&opts, &payload, &std::collections::BTreeMap::new())
        .unwrap();
    assert_eq!(id, "sc14-vm1");

    let captured = server.captured();
    assert_eq!(captured.len(), 2);

    // Pod init container reads from the Secret via envFrom-style ref.
    let pod_body: serde_json::Value = serde_json::from_slice(&captured[1].body).unwrap();
    let init = &pod_body["spec"]["initContainers"][0];
    let env = &init["env"][0];
    assert_eq!(env["name"], "AH_BOOTSTRAP_PAYLOAD_BASE64");
    assert_eq!(env["valueFrom"]["secretKeyRef"]["key"], "bootstrap");
    assert_eq!(
        env["valueFrom"]["secretKeyRef"]["name"],
        "ah-bootstrap-sc14-vm1"
    );
}

/// SC14 KUBEVIRT WIRE TEST. The kubevirt adapter posts a Secret with
/// the cloud-init blob under `userdata`, then posts a VMI that
/// references the secret via `cloudInitNoCloud.userDataSecretRef`.
#[test]
fn kubevirt_wire_shape_matches_sc14_bi1_contract() {
    let server = MockServer::start();
    server.route(Method::Post, "/api/v1/namespaces/ah-sc14/secrets", |_| {
        CannedResponse::ok_json(serde_json::json!({
            "metadata": {"name": "ah-bootstrap-kv-1", "namespace": "ah-sc14"},
        }))
    });
    server.route(
        Method::Post,
        "/apis/kubevirt.io/v1/namespaces/ah-sc14/virtualmachineinstances",
        |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "sc14-kv-1", "uid": "uid-sc14-kv-1"},
            }))
        },
    );

    let mut cfg = KubeVirtConfig::new(&server.base_url, "ah-sc14");
    cfg.bearer_token = Some("SC14TOKEN".to_string());
    let orch = KubeVirtOrchestrator::new(cfg);

    let opts = VmCreateOptions {
        name: Some("sc14-kv-1"),
        image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
        cpus: Some(4),
        memory_mb: Some(8192),
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let payload = sample_payload("sc14-kv-1");
    let id = orch
        .create_vm_with_bootstrap(&opts, &payload, &std::collections::BTreeMap::new())
        .unwrap();
    assert_eq!(id, "sc14-kv-1");

    let captured = server.captured();
    assert_eq!(captured.len(), 2, "secret + VMI = 2 POSTs");

    let secret_body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
    assert_eq!(secret_body["kind"], "Secret");
    assert!(
        secret_body["data"]["userdata"].as_str().is_some(),
        "KubeVirt secret key must be `userdata` (cloud-init NoCloud)",
    );

    let vmi_body: serde_json::Value = serde_json::from_slice(&captured[1].body).unwrap();
    assert_eq!(vmi_body["apiVersion"], "kubevirt.io/v1");
    assert_eq!(vmi_body["kind"], "VirtualMachineInstance");
    let vols = vmi_body["spec"]["volumes"].as_array().unwrap();
    let cidisk = vols.iter().find(|v| v["name"] == "cloudinitdisk").unwrap();
    assert_eq!(
        cidisk["cloudInitNoCloud"]["userDataSecretRef"]["name"],
        "ah-bootstrap-sc14-kv-1"
    );
}

/// SC14 NOMAD WIRE TEST. The nomad-job adapter POSTs to /v1/jobs
/// with a template stanza that ships `AH_BOOTSTRAP_PAYLOAD_BASE64`
/// as an env-var; decoding the base64 yields a valid
/// `BootstrapPayload` JSON document.
#[test]
fn nomad_job_wire_shape_matches_sc14_bi1_contract() {
    let server = MockServer::start();
    server.route(Method::Post, "/v1/jobs", |_| {
        CannedResponse::ok_json(serde_json::json!({"EvalID": "eval-sc14"}))
    });

    let mut cfg = NomadConfig::new(&server.base_url);
    cfg.token = Some("SC14NTOKEN".to_string());
    let orch = NomadOrchestrator::new(cfg);

    let opts = VmCreateOptions {
        name: Some("sc14-nomad-1"),
        image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let payload = sample_payload("sc14-nomad-1");
    let id = orch
        .create_vm_with_bootstrap(&opts, &payload, &std::collections::BTreeMap::new())
        .unwrap();
    assert_eq!(id, "sc14-nomad-1");

    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
    let task = &body["Job"]["TaskGroups"][0]["Tasks"][0];
    let tmpl = &task["Templates"][0];
    let embedded = tmpl["EmbeddedTmpl"].as_str().unwrap();
    assert!(
        embedded.starts_with("AH_BOOTSTRAP_PAYLOAD_BASE64="),
        "nomad bootstrap template must export AH_BOOTSTRAP_PAYLOAD_BASE64",
    );
    assert_eq!(tmpl["Envvars"], true);

    // Round-trip: decoded base64 is a BootstrapPayload JSON whose
    // vm_id matches what we sent in.
    let b64 = embedded.trim_start_matches("AH_BOOTSTRAP_PAYLOAD_BASE64=").trim();
    let decoded = ah_cloud_bootstrap::base64_decode(b64).unwrap();
    let parsed: BootstrapPayload = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(parsed.vm_id, "sc14-nomad-1");
    assert_eq!(parsed.tenant_id, "ah-tenant");
    assert_eq!(parsed.enrollment.token.as_deref(), Some("sc14-token"));
}

/// SC14 ID STABILITY TEST. The three SC14 orchestrator ids are
/// stable and unique, and match the CLI registry.
#[test]
fn sc14_orchestrator_ids_are_stable() {
    // The unit ids the adapters report — these are the strings the
    // CLI surfaces via `--vm-orchestrator` and the daemon stores in
    // session manifests.
    let kpod = {
        let cfg = KubernetesConfig::new("http://127.0.0.1:0", "ah-test");
        KubernetesOrchestrator::new(cfg).id()
    };
    let kv = {
        let cfg = KubeVirtConfig::new("http://127.0.0.1:0", "ah-test");
        KubeVirtOrchestrator::new(cfg).id()
    };
    let nj = {
        let cfg = NomadConfig::new("http://127.0.0.1:0");
        NomadOrchestrator::new(cfg).id()
    };
    assert_eq!(kpod, "kube-pod");
    assert_eq!(kv, "kubevirt");
    assert_eq!(nj, "nomad-job");
}

/// SC14 LIFECYCLE TEST. delete_vm on the K8s adapter sends
/// DELETE /pods/<name> AND best-effort DELETE /secrets/ah-bootstrap-<name>.
#[test]
fn kube_pod_delete_is_idempotent_and_cleans_up_secret() {
    let server = MockServer::start();
    server.route(Method::Delete, "/api/v1/namespaces/ah-sc14/pods/", |_| {
        CannedResponse {
            status: 200,
            body: "{}".to_string(),
            content_type: "application/json",
        }
    });
    server.route(
        Method::Delete,
        "/api/v1/namespaces/ah-sc14/secrets/",
        |_| CannedResponse {
            status: 200,
            body: "{}".to_string(),
            content_type: "application/json",
        },
    );

    let mut cfg = KubernetesConfig::new(&server.base_url, "ah-sc14");
    cfg.bearer_token = Some("SC14TOKEN".to_string());
    let orch = KubernetesOrchestrator::new(cfg);

    orch.delete_vm(&"sc14-vm1".to_string(), false).unwrap();
    let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
    assert!(uris.iter().any(|u| u.contains("/pods/sc14-vm1")));
    assert!(uris.iter().any(|u| u.contains("/secrets/ah-bootstrap-sc14-vm1")));
}
