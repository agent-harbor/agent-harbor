// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Cloud-VM enrollment endpoints (M13).
//!
//! Covers the verification entries listed in
//! `milestones/Executor-Enrollment.plan.org §M13.Verification`:
//!
//! 1. `enroll_jwt_happy_path_issues_svid`
//! 2. `enroll_jwt_replay_rejected`
//! 3. `enroll_jwt_expired_rejected`
//! 4. `enroll_aws_iid_validates_against_signing_keys`
//! 5. `bootstrap_pickup_token_single_use`
//! 6. `bootstrap_pickup_unknown_vm_rejected`
//!
//! The 7th verification entry (`access_point_handshake_accepts_bootstrap_jwt`)
//! lives in `crates/ah-cli/tests/access_point_spiffe_tests.rs` per the
//! plan-file spec.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::BootstrapPickupStore;
use ah_rest_server::enrollment::EnrollmentService;
use ah_rest_server::enrollment::iid::{AwsIidDocument, AwsIidProof, JwtFreshnessClaims};
use ah_rest_server::enrollment::pickup::PickupTokenIssuer;
use ah_rest_server::enrollment::svid::SvidIssuer;
use ah_rest_server::enrollment::tokens::{BootstrapTokenIssuer, BootstrapTokenScope};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ed25519_dalek::{Signer, SigningKey};
use rand::rngs::OsRng;
use reqwest::Client;
use serde_json::json;
use serial_test::serial;
use tokio::task::JoinHandle;

/// Spawn a test server with a pre-configured `EnrollmentService`. The
/// returned tuple holds the base URL, the abort handle, and the service
/// reference (so the test body can mint tokens against the same keys
/// the server holds).
async fn spawn_test_server() -> (String, JoinHandle<()>, EnrollmentService) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();

    // Replace the default mock-deps enrollment service with one that
    // uses a known token-issuer secret + a freshly-minted IID
    // verifier so test code can mint matching tokens.
    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        b"deterministic-m13-test-secret".to_vec(),
    ));
    let svid_issuer = Arc::new(SvidIssuer::new_self_signed_ca("M13 Test CA"));
    let aws_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new());
    let gcp_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());
    let azure_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());

    let service = EnrollmentService {
        token_issuer,
        svid_issuer,
        aws_iid_verifier,
        gcp_iid_verifier,
        azure_iid_verifier,
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service.clone());

    let server = Server::with_state(config, state).await.expect("server");
    let base = format!("http://{}", addr);
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&base).await;
    (base, handle, service)
}

async fn wait_for_health(base: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(r) = client.get(&healthz).send().await {
            if r.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server didn't become healthy: {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn scope(vm: &str, tenant: &str) -> BootstrapTokenScope {
    BootstrapTokenScope {
        owner_user_id: None,
        vm_id: vm.to_string(),
        org_id: tenant.to_string(),
        team_id: None,
        project_id: Some("proj".to_string()),
        feature_set_hint: vec![],
        expires_at: None,
        session: None,
        managed: None,
    }
}

/// A fresh JWT-style freshness/replay claim block: `iat == now`, a
/// future `exp`, and a random `jti` so each minted proof is single-use
/// and within the freshness window.
fn fresh_claims() -> JwtFreshnessClaims {
    let now = chrono::Utc::now().timestamp();
    JwtFreshnessClaims {
        iat: Some(now),
        exp: Some(now + 300),
        jti: Some(uuid::Uuid::new_v4().to_string()),
        sub: None,
        aud: None,
    }
}

fn extract_spiffe_uri_from_pem(pem_str: &str) -> Option<String> {
    use x509_parser::prelude::*;
    let parsed = ::pem::parse(pem_str).ok()?;
    let (_, cert) = X509Certificate::from_der(parsed.contents()).ok()?;
    let san = cert.subject_alternative_name().ok()??;
    for name in &san.value.general_names {
        if let GeneralName::URI(uri) = name {
            if uri.starts_with("spiffe://") {
                return Some(uri.to_string());
            }
        }
    }
    None
}

fn cert_not_after_unix_from_pem(pem_str: &str) -> Option<i64> {
    use x509_parser::prelude::*;
    let parsed = ::pem::parse(pem_str).ok()?;
    let (_, cert) = X509Certificate::from_der(parsed.contents()).ok()?;
    Some(cert.validity().not_after.timestamp())
}

// =============================================================================
// 1. enroll_jwt_happy_path_issues_svid
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_jwt_happy_path_issues_svid() {
    let (base, handle, service) = spawn_test_server().await;

    let minted = service.token_issuer.mint(scope("foo", "bar")).expect("mint token");

    let client = Client::new();
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({
            "method": "jwt_token",
            "proof": { "token": minted.token },
        }))
        .send()
        .await
        .expect("post enroll");

    let status = r.status().as_u16();
    let body: serde_json::Value = r.json().await.expect("json");
    assert_eq!(
        status,
        200,
        "expected 200, body: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    let spiffe_id = body["spiffe_id"].as_str().expect("spiffe_id present");
    assert_eq!(spiffe_id, "spiffe://ah.local/ah/executor/foo");
    let cert_pem = body["cert_pem"].as_str().expect("cert_pem present");

    let san_spiffe = extract_spiffe_uri_from_pem(cert_pem).expect("SVID has SPIFFE SAN");
    assert_eq!(san_spiffe, spiffe_id);

    let not_after = cert_not_after_unix_from_pem(cert_pem).expect("read not_after");
    let now = chrono::Utc::now().timestamp();
    assert!(not_after > now, "cert must still be valid");
    assert_eq!(
        not_after,
        ah_executor_control_proto::svid_renewal::UNBOUNDED_NOT_AFTER_UNIX,
        "an SVID does not expire unless a lifetime is configured (Identity-Lifetimes.md)"
    );

    assert_eq!(body["org_id"].as_str(), Some("bar"));
    assert_eq!(body["vm_id"].as_str(), Some("foo"));

    handle.abort();
}

// =============================================================================
// 2. enroll_jwt_replay_rejected
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_jwt_replay_rejected() {
    let (base, handle, service) = spawn_test_server().await;
    let minted = service.token_issuer.mint(scope("foo-replay", "bar")).expect("mint token");

    let client = Client::new();
    let body = json!({ "method": "jwt_token", "proof": { "token": minted.token } });

    // First call: 200.
    let r1 = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&body)
        .send()
        .await
        .expect("first POST");
    assert_eq!(r1.status().as_u16(), 200);

    // Second call: 409 token_already_used.
    let r2 = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&body)
        .send()
        .await
        .expect("second POST");
    assert_eq!(r2.status().as_u16(), 409);
    let err_body: serde_json::Value = r2.json().await.expect("err body");
    assert_eq!(err_body["error"].as_str(), Some("token_already_used"));

    handle.abort();
}

// =============================================================================
// 3. enroll_jwt_expired_rejected
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_jwt_expired_rejected() {
    let (base, handle, service) = spawn_test_server().await;
    let past = chrono::Utc::now().timestamp() - 60 * 60;
    let minted = service
        .token_issuer
        .mint_with_explicit_exp(scope("foo-expired", "bar"), past)
        .expect("mint expired");

    let client = Client::new();
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({ "method": "jwt_token", "proof": { "token": minted.token } }))
        .send()
        .await
        .expect("POST");

    assert_eq!(r.status().as_u16(), 401);
    let err_body: serde_json::Value = r.json().await.expect("err body");
    assert_eq!(err_body["error"].as_str(), Some("token_expired"));

    handle.abort();
}

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_jwt_malformed_token_uses_stable_invalid_token_detail() {
    let (base, handle, _service) = spawn_test_server().await;

    let r = Client::new()
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({
            "method": "jwt_token",
            "proof": { "token": "not-a-jwt-with-parser-detail" },
        }))
        .send()
        .await
        .expect("post enroll");

    assert_eq!(r.status().as_u16(), 401);
    let body: serde_json::Value = r.json().await.expect("err body");
    assert_eq!(body["error"].as_str(), Some("invalid_token"));
    assert_eq!(
        body["detail"].as_str(),
        Some("bootstrap token is invalid"),
        "malformed bootstrap tokens must not expose jsonwebtoken parser detail"
    );
    assert!(
        !body.to_string().contains("Base64") && !body.to_string().contains("JSON"),
        "parser diagnostics leaked in invalid_token response: {body}"
    );

    handle.abort();
}

// =============================================================================
// 4. enroll_aws_iid_validates_against_signing_keys
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_aws_iid_validates_against_signing_keys() {
    let (base, handle, service) = spawn_test_server().await;

    // Generate a synthetic signing key for the test "AWS region".
    let sk = SigningKey::generate(&mut OsRng);
    let key_id = service.aws_iid_verifier.add_trusted_key(sk.verifying_key());

    // Build an instance-identity-document and detached signature.
    let doc = AwsIidDocument {
        instance_id: "i-0a1b2c3d".to_string(),
        region: "us-east-1".to_string(),
        account_id: "123456789012".to_string(),
        org_id: "tenant-iid".to_string(),
        project_id: Some("proj".to_string()),
        pending_time: Some(chrono::Utc::now().timestamp()),
    };
    let doc_bytes = serde_json::to_vec(&doc).expect("serialize doc");
    let sig = sk.sign(&doc_bytes);
    let proof = AwsIidProof {
        document: B64.encode(&doc_bytes),
        signature: B64.encode(sig.to_bytes()),
        key_id,
    };

    let client = Client::new();
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({
            "method": "iid_aws",
            "proof": proof,
        }))
        .send()
        .await
        .expect("POST iid_aws");

    let status = r.status().as_u16();
    let body: serde_json::Value = r.json().await.expect("json");
    assert_eq!(
        status,
        200,
        "expected 200, body: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    let spiffe_id = body["spiffe_id"].as_str().expect("spiffe_id present");
    assert_eq!(spiffe_id, "spiffe://ah.local/ah/executor/i-0a1b2c3d");
    assert_eq!(body["org_id"].as_str(), Some("tenant-iid"));

    let cert_pem = body["cert_pem"].as_str().expect("cert_pem present");
    let san = extract_spiffe_uri_from_pem(cert_pem).expect("cert has SPIFFE SAN");
    assert_eq!(san, "spiffe://ah.local/ah/executor/i-0a1b2c3d");

    handle.abort();
}

// =============================================================================
// 5. bootstrap_pickup_token_single_use
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn bootstrap_pickup_token_single_use() {
    let (base, handle, service) = spawn_test_server().await;

    let pickup_issuer = PickupTokenIssuer::with_secret(b"deterministic-m13-test-secret".to_vec());
    let minted = pickup_issuer.mint("vm-pickup-1").expect("mint pickup token");

    // Populate the staging store with a known payload.
    let payload = serde_json::to_vec(&json!({
        "schema_version": 1,
        "vm_id": "vm-pickup-1",
        "org_id": "tenant-pickup",
        "creator": null,
        "enrollment": {
            "server_url": "https://ap.example.com",
            "method": "jwt_token",
            "token": "embedded-bootstrap-token",
        },
    }))
    .expect("serialize payload");

    let store = BootstrapPickupStore::new(service.db.pool());
    store
        .stage(
            "vm-pickup-1",
            &minted.token,
            &minted.jti,
            minted.exp_unix,
            &payload,
            chrono::Utc::now().timestamp(),
        )
        .await
        .expect("stage pickup row");

    let client = Client::new();
    let url = format!("{}/api/v1/executors/bootstrap-pickup/vm-pickup-1", base);

    let r1 = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", minted.token))
        .send()
        .await
        .expect("first redeem");
    assert_eq!(r1.status().as_u16(), 200);
    let returned: serde_json::Value = r1.json().await.expect("payload json");
    assert_eq!(returned["vm_id"].as_str(), Some("vm-pickup-1"));
    assert_eq!(returned["org_id"].as_str(), Some("tenant-pickup"));

    // Second redemption: 409 token_already_used.
    let r2 = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", minted.token))
        .send()
        .await
        .expect("second redeem");
    assert_eq!(r2.status().as_u16(), 409);
    let err: serde_json::Value = r2.json().await.expect("err json");
    assert_eq!(err["error"].as_str(), Some("token_already_used"));

    handle.abort();
}

// =============================================================================
// 6. bootstrap_pickup_unknown_vm_rejected
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn bootstrap_pickup_unknown_vm_rejected() {
    let (base, handle, _service) = spawn_test_server().await;

    let client = Client::new();
    let vm_id = uuid::Uuid::new_v4().to_string();
    let url = format!("{}/api/v1/executors/bootstrap-pickup/{}", base, vm_id);
    let r = client
        .post(&url)
        .header("Authorization", "Bearer any-token")
        .send()
        .await
        .expect("POST unknown vm");
    assert_eq!(r.status().as_u16(), 404);
    let err: serde_json::Value = r.json().await.expect("err json");
    assert_eq!(err["error"].as_str(), Some("vm_unknown"));

    handle.abort();
}

// =============================================================================
// Coverage: malformed-proof rejection for workload-identity IID methods
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_workload_identity_malformed_proof_returns_400() {
    let (base, handle, _service) = spawn_test_server().await;
    let client = Client::new();

    // SC13 made GCP + Azure supported; SC29 (AF 4.1) then implemented the
    // OCI / K8s / Nomad workload-identity verifiers, so none of these
    // methods return `501 method_not_supported` any longer (see
    // specs/Accumulated-Followups.md §4.1 — DONE). A request that
    // names a supported method but carries an unparseable proof body is
    // now rejected with a structured `400 invalid_proof` rather than a
    // 501, matching the GCP/Azure/AWS handlers' contract.
    for method in ["iid_oci", "k8s_projected_token", "nomad_workload_identity"] {
        let r = client
            .post(format!("{}/api/v1/executors/enroll", base))
            .json(&json!({ "method": method, "proof": {} }))
            .send()
            .await
            .expect("POST");
        assert_eq!(
            r.status().as_u16(),
            400,
            "method `{}` should reject a malformed proof with 400",
            method
        );
        let body: serde_json::Value = r.json().await.expect("err body");
        assert_eq!(body["error"].as_str(), Some("invalid_proof"));
    }

    handle.abort();
}

// =============================================================================
// SC13: enroll_gcp_iid_validates_against_signing_keys
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_gcp_iid_validates_against_signing_keys() {
    use ah_rest_server::enrollment::iid::{GcpIidDocument, GcpIidProof};

    let (base, handle, service) = spawn_test_server().await;

    let sk = SigningKey::generate(&mut OsRng);
    let key_id = service.gcp_iid_verifier.add_trusted_key(sk.verifying_key());

    let doc = GcpIidDocument {
        instance_id: "gce-9876543210".to_string(),
        zone: "us-central1-a".to_string(),
        project_number: "1234567890".to_string(),
        org_id: "tenant-gcp".to_string(),
        project_id: Some("ah-prod".to_string()),
        freshness: fresh_claims(),
    };
    let doc_bytes = serde_json::to_vec(&doc).expect("serialize doc");
    let sig = sk.sign(&doc_bytes);
    let proof = GcpIidProof {
        document: B64.encode(&doc_bytes),
        signature: B64.encode(sig.to_bytes()),
        key_id,
    };

    let client = Client::new();
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({"method": "iid_gcp", "proof": proof}))
        .send()
        .await
        .expect("POST iid_gcp");
    let status = r.status().as_u16();
    let body: serde_json::Value = r.json().await.expect("json");
    assert_eq!(
        status,
        200,
        "expected 200, body: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
    assert_eq!(
        body["spiffe_id"].as_str(),
        Some("spiffe://ah.local/ah/executor/gce-9876543210")
    );
    assert_eq!(body["org_id"].as_str(), Some("tenant-gcp"));

    handle.abort();
}

// =============================================================================
// SC29 (AF 4.1): workload-identity enrollment methods
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_workload_identity_methods_validate_and_issue_svids() {
    use ah_rest_server::enrollment::iid::{WorkloadIdentityDocument, WorkloadIdentityProof};

    let (base, handle, service) = spawn_test_server().await;
    let client = Client::new();

    // Each method verifies against its own trusted-signer table and
    // issues an SVID bound to the asserted workload id.
    let cases: [(
        &str,
        &ah_rest_server::enrollment::iid::GenericIidVerifier,
        &str,
    ); 3] = [
        (
            "iid_oci",
            &service.oci_iid_verifier,
            "ocid1.instance.oc1..abc",
        ),
        (
            "k8s_projected_token",
            &service.k8s_token_verifier,
            "pod-uid-1234",
        ),
        (
            "nomad_workload_identity",
            &service.nomad_workload_verifier,
            "alloc-5678",
        ),
    ];
    for (method, verifier, instance) in cases {
        let sk = SigningKey::generate(&mut OsRng);
        let key_id = verifier.add_trusted_key(sk.verifying_key());
        let doc = WorkloadIdentityDocument {
            instance_id: instance.to_string(),
            org_id: "tenant-wi".to_string(),
            project_id: Some("ah-prod".to_string()),
            freshness: fresh_claims(),
        };
        let doc_bytes = serde_json::to_vec(&doc).unwrap();
        let sig = sk.sign(&doc_bytes);
        let proof = WorkloadIdentityProof {
            document: B64.encode(&doc_bytes),
            signature: B64.encode(sig.to_bytes()),
            key_id,
        };
        let r = client
            .post(format!("{}/api/v1/executors/enroll", base))
            .json(&json!({"method": method, "proof": proof}))
            .send()
            .await
            .expect("POST enroll");
        let status = r.status().as_u16();
        let body: serde_json::Value = r.json().await.unwrap();
        assert_eq!(
            status,
            200,
            "method {method}: {}",
            serde_json::to_string_pretty(&body).unwrap()
        );
        assert_eq!(
            body["spiffe_id"].as_str(),
            Some(format!("spiffe://ah.local/ah/executor/{instance}").as_str()),
        );
        assert_eq!(body["org_id"].as_str(), Some("tenant-wi"));
    }

    // An untrusted signer fails closed (401), not a 200.
    let sk = SigningKey::generate(&mut OsRng);
    let doc = WorkloadIdentityDocument {
        instance_id: "x".into(),
        org_id: "t".into(),
        project_id: None,
        freshness: fresh_claims(),
    };
    let doc_bytes = serde_json::to_vec(&doc).unwrap();
    let sig = sk.sign(&doc_bytes);
    let proof = WorkloadIdentityProof {
        document: B64.encode(&doc_bytes),
        signature: B64.encode(sig.to_bytes()),
        key_id: "deadbeef-not-trusted".to_string(),
    };
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({"method": "iid_oci", "proof": proof}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        401,
        "untrusted signer must be rejected",
    );

    handle.abort();
}

// =============================================================================
// SC13: enroll_azure_iid_validates_against_signing_keys
// =============================================================================

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_azure_iid_validates_against_signing_keys() {
    use ah_rest_server::enrollment::iid::{AzureIidDocument, AzureIidProof};

    let (base, handle, service) = spawn_test_server().await;

    let sk = SigningKey::generate(&mut OsRng);
    let key_id = service.azure_iid_verifier.add_trusted_key(sk.verifying_key());

    let doc = AzureIidDocument {
        vm_id: "ah-vm-azure-01".to_string(),
        subscription_id: "00000000-0000-0000-0000-000000000000".to_string(),
        resource_group_name: "rg-ah".to_string(),
        org_id: "tenant-azure".to_string(),
        project_id: Some("ah-prod".to_string()),
        freshness: fresh_claims(),
    };
    let doc_bytes = serde_json::to_vec(&doc).expect("serialize doc");
    let sig = sk.sign(&doc_bytes);
    let proof = AzureIidProof {
        document: B64.encode(&doc_bytes),
        signature: B64.encode(sig.to_bytes()),
        key_id,
    };

    let client = Client::new();
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({"method": "iid_azure", "proof": proof}))
        .send()
        .await
        .expect("POST iid_azure");
    let status = r.status().as_u16();
    let body: serde_json::Value = r.json().await.expect("json");
    assert_eq!(
        status,
        200,
        "expected 200, body: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
    assert_eq!(
        body["spiffe_id"].as_str(),
        Some("spiffe://ah.local/ah/executor/ah-vm-azure-01")
    );
    assert_eq!(body["org_id"].as_str(), Some("tenant-azure"));

    handle.abort();
}

// =============================================================================
// SECURITY: replay/freshness binding for the IID / workload-identity paths.
//
// Each signed attestation document is now bound to (1) a freshness window
// and (2) a single-use key consumed via the shared `enrollment_jtis`
// store, so a captured proof cannot be re-POSTed to mint fresh SVIDs.
// These tests assert: a fresh proof enrolls once; the SAME proof replayed
// is rejected (409 token_already_used); an out-of-window proof is rejected
// (401 token_expired); and a proof with no freshness anchor fails closed.
// =============================================================================

/// Build a signed workload-identity proof JSON value for `method`, using
/// `verifier`'s trusted key, with the given freshness claims.
fn signed_wi_proof(
    verifier: &ah_rest_server::enrollment::iid::GenericIidVerifier,
    instance: &str,
    freshness: JwtFreshnessClaims,
) -> serde_json::Value {
    use ah_rest_server::enrollment::iid::{WorkloadIdentityDocument, WorkloadIdentityProof};
    let sk = SigningKey::generate(&mut OsRng);
    let key_id = verifier.add_trusted_key(sk.verifying_key());
    let doc = WorkloadIdentityDocument {
        instance_id: instance.to_string(),
        org_id: "tenant-replay".to_string(),
        project_id: None,
        freshness,
    };
    let doc_bytes = serde_json::to_vec(&doc).unwrap();
    let sig = sk.sign(&doc_bytes);
    let proof = WorkloadIdentityProof {
        document: B64.encode(&doc_bytes),
        signature: B64.encode(sig.to_bytes()),
        key_id,
    };
    serde_json::to_value(proof).unwrap()
}

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_workload_identity_replay_rejected() {
    let (base, handle, service) = spawn_test_server().await;
    let client = Client::new();

    // One representative arm per shared verifier type. Each uses a fresh
    // proof carrying a unique jti; the same proof replayed is rejected.
    let cases: [(
        &str,
        &ah_rest_server::enrollment::iid::GenericIidVerifier,
        &str,
    ); 3] = [
        ("iid_oci", &service.oci_iid_verifier, "ocid-replay-1"),
        (
            "k8s_projected_token",
            &service.k8s_token_verifier,
            "pod-replay-1",
        ),
        (
            "nomad_workload_identity",
            &service.nomad_workload_verifier,
            "alloc-replay-1",
        ),
    ];

    for (method, verifier, instance) in cases {
        let proof = signed_wi_proof(verifier, instance, fresh_claims());
        let body = json!({ "method": method, "proof": proof });

        let r1 = client
            .post(format!("{}/api/v1/executors/enroll", base))
            .json(&body)
            .send()
            .await
            .expect("first POST");
        assert_eq!(r1.status().as_u16(), 200, "method {method}: first enroll");

        // Replay the identical proof → 409 token_already_used.
        let r2 = client
            .post(format!("{}/api/v1/executors/enroll", base))
            .json(&body)
            .send()
            .await
            .expect("replay POST");
        assert_eq!(
            r2.status().as_u16(),
            409,
            "method {method}: replay must be rejected"
        );
        let err: serde_json::Value = r2.json().await.unwrap();
        assert_eq!(err["error"].as_str(), Some("token_already_used"));
    }

    handle.abort();
}

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_workload_identity_stale_iat_rejected() {
    let (base, handle, service) = spawn_test_server().await;
    let client = Client::new();

    let now = chrono::Utc::now().timestamp();
    let stale = JwtFreshnessClaims {
        iat: Some(now - 60 * 60), // an hour old — well outside the window
        exp: Some(now + 300),
        jti: Some(uuid::Uuid::new_v4().to_string()),
        sub: None,
        aud: None,
    };
    let proof = signed_wi_proof(&service.oci_iid_verifier, "ocid-stale", stale);
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({ "method": "iid_oci", "proof": proof }))
        .send()
        .await
        .expect("POST stale");
    assert_eq!(r.status().as_u16(), 401, "stale iat must be rejected");
    let err: serde_json::Value = r.json().await.unwrap();
    assert_eq!(err["error"].as_str(), Some("token_expired"));

    handle.abort();
}

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_workload_identity_missing_freshness_rejected() {
    let (base, handle, service) = spawn_test_server().await;
    let client = Client::new();

    // No `iat` at all → fail closed (400 invalid_proof).
    let no_freshness = JwtFreshnessClaims::default();
    let proof = signed_wi_proof(&service.k8s_token_verifier, "pod-no-fresh", no_freshness);
    let r = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({ "method": "k8s_projected_token", "proof": proof }))
        .send()
        .await
        .expect("POST no-freshness");
    assert_eq!(
        r.status().as_u16(),
        400,
        "missing freshness must fail closed"
    );
    let err: serde_json::Value = r.json().await.unwrap();
    assert_eq!(err["error"].as_str(), Some("invalid_proof"));

    handle.abort();
}

#[tokio::test]
#[serial(m13_api_test)]
async fn enroll_aws_iid_replay_and_stale_rejected() {
    let (base, handle, service) = spawn_test_server().await;
    let client = Client::new();

    let sk = SigningKey::generate(&mut OsRng);
    let key_id = service.aws_iid_verifier.add_trusted_key(sk.verifying_key());
    let now = chrono::Utc::now().timestamp();

    let make_proof = |instance: &str, pending: i64| {
        let doc = AwsIidDocument {
            instance_id: instance.to_string(),
            region: "us-east-1".to_string(),
            account_id: "123456789012".to_string(),
            org_id: "tenant-aws-replay".to_string(),
            project_id: None,
            pending_time: Some(pending),
        };
        let doc_bytes = serde_json::to_vec(&doc).unwrap();
        let sig = sk.sign(&doc_bytes);
        AwsIidProof {
            document: B64.encode(&doc_bytes),
            signature: B64.encode(sig.to_bytes()),
            key_id: key_id.clone(),
        }
    };

    // Fresh document enrolls once.
    let fresh = make_proof("i-aws-replay", now);
    let body = json!({ "method": "iid_aws", "proof": fresh });
    let r1 = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&body)
        .send()
        .await
        .expect("first POST");
    assert_eq!(r1.status().as_u16(), 200, "fresh AWS IID enrolls");

    // Same document replayed → 409 token_already_used.
    let r2 = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&body)
        .send()
        .await
        .expect("replay POST");
    assert_eq!(r2.status().as_u16(), 409, "AWS IID replay rejected");
    let err: serde_json::Value = r2.json().await.unwrap();
    assert_eq!(err["error"].as_str(), Some("token_already_used"));

    // A document with an old `pendingTime` → 401 token_expired.
    let stale = make_proof("i-aws-stale", now - 60 * 60);
    let r3 = client
        .post(format!("{}/api/v1/executors/enroll", base))
        .json(&json!({ "method": "iid_aws", "proof": stale }))
        .send()
        .await
        .expect("stale POST");
    assert_eq!(r3.status().as_u16(), 401, "stale AWS IID rejected");
    let err3: serde_json::Value = r3.json().await.unwrap();
    assert_eq!(err3["error"].as_str(), Some("token_expired"));

    handle.abort();
}
