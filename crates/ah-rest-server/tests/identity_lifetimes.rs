// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor SVID lifetimes (`specs/Identity-Lifetimes.md`, operator decision
//! 2026-11-10): an SVID does not expire unless a lifetime is configured, an
//! expired but unrevoked SVID is renewed instead of becoming terminal, only an
//! identity's newest issuance renews once it has expired, and a revoked one
//! never renews.
//!
//! The certificates here really expire (a configured lifetime of a few
//! seconds), so the renewal path is exercised with a leaf the TLS stack would
//! refuse, as an executor that stayed disconnected past its lifetime holds.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::IssuedSvidStore;
use ah_rest_server::enrollment::EnrollmentService;
use ah_rest_server::enrollment::tokens::{BootstrapTokenIssuer, BootstrapTokenScope};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use reqwest::Client;
use serde_json::{Value, json};
use serial_test::serial;
use tokio::task::JoinHandle;

/// `notAfter` of a certificate that does not expire (RFC 5280 §4.1.2.5).
const NO_EXPIRY: i64 = 253_402_300_799;

/// A served server whose enrollment service issues SVIDs living
/// `lifetime_secs` (`None`: the default).
async fn spawn(lifetime_secs: Option<i64>) -> (String, JoinHandle<()>, EnrollmentService) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read addr");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();
    let mut service =
        EnrollmentService::new_for_tests(Arc::clone(&state.db)).with_token_issuer(Arc::new(
            BootstrapTokenIssuer::with_secret(b"identity-lifetimes-test-secret".to_vec()),
        ));
    service.svid_lifetime_secs = lifetime_secs;
    state.enrollment_service = Some(service.clone());
    let server = Server::with_state(config, state).await.expect("server");
    let base = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !client
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (base, handle, service)
}

/// An executor's SVID: the enroll (or renewal) response.
struct Svid {
    body: Value,
}

impl Svid {
    fn cert_pem(&self) -> &str {
        self.body["cert_pem"].as_str().expect("cert_pem")
    }
    fn serial(&self) -> &str {
        self.body["serial_hex"].as_str().expect("serial_hex")
    }
    fn not_after(&self) -> i64 {
        use x509_parser::prelude::FromDer as _;
        let der = rustls_pemfile::certs(&mut self.cert_pem().as_bytes())
            .next()
            .expect("a certificate")
            .expect("decode the certificate");
        let (_, cert) =
            x509_parser::certificate::X509Certificate::from_der(der.as_ref()).expect("parse");
        cert.validity().not_after.timestamp()
    }
}

async fn enroll(base: &str, service: &EnrollmentService, vm: &str) -> Svid {
    let minted = service
        .token_issuer
        .mint(BootstrapTokenScope {
            owner_user_id: None,
            vm_id: vm.to_string(),
            org_id: "org-lifetimes".to_string(),
            team_id: None,
            project_id: None,
            feature_set_hint: vec![],
            expires_at: None,
            session: None,
            managed: None,
        })
        .expect("mint a bootstrap token");
    let response = Client::new()
        .post(format!("{base}/api/v1/executors/enroll"))
        .json(&json!({ "method": "jwt_token", "proof": { "token": minted.token } }))
        .send()
        .await
        .expect("POST enroll");
    assert_eq!(response.status().as_u16(), 200, "enroll");
    Svid {
        body: response.json().await.expect("enroll body"),
    }
}

/// Renew `svid` with a proof signed by its own key (the daemon's renewal);
/// the status and the body.
async fn renew(base: &str, svid: &Svid) -> (u16, Value) {
    let key_pem = svid.body["key_pem"].as_str().expect("key_pem");
    let key = rustls_pemfile::private_key(&mut key_pem.as_bytes())
        .expect("decode the key")
        .expect("a private key");
    let org_id = svid.body["org_id"].as_str().expect("org_id");
    let signed_at = chrono::Utc::now().timestamp();
    let signature = ah_executor_control_proto::svid_renewal::sign(
        key.secret_der(),
        svid.serial(),
        org_id,
        signed_at,
    )
    .expect("sign the renewal");
    let response = Client::new()
        .post(format!("{base}/api/v1/executors/enroll"))
        .json(&json!({
            "method": ah_executor_control_proto::svid_renewal::SVID_RENEWAL_METHOD,
            "proof": {
                "cert_pem": svid.cert_pem(),
                "org_id": org_id,
                "signed_at": signed_at,
                "signature": B64.encode(signature),
            },
        }))
        .send()
        .await
        .expect("POST renewal");
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// Wait until every one of `svids` has expired, plus a second so that the
/// next renewal proof is signed in a second of its own.
async fn wait_past_expiry(svids: &[&Svid]) {
    let latest = svids.iter().map(|svid| svid.not_after()).max().expect("an SVID");
    while chrono::Utc::now().timestamp() <= latest {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_millis(1_100)).await;
}

#[tokio::test]
#[serial(identity_lifetimes)]
async fn identity_lifetimes_an_svid_does_not_expire_by_default() {
    let (base, handle, service) = spawn(None).await;
    let svid = enroll(&base, &service, "default-lifetime").await;
    let row = IssuedSvidStore::new(service.db.pool())
        .get_by_serial(svid.serial())
        .await
        .expect("read the issuance")
        .expect("the issuance is recorded");
    handle.abort();

    assert_eq!(
        svid.not_after(),
        NO_EXPIRY,
        "an SVID has no expiry unless a lifetime is configured"
    );
    assert_eq!(row.expires_at, NO_EXPIRY, "the issuance records no expiry");
}

#[tokio::test]
#[serial(identity_lifetimes)]
async fn identity_lifetimes_an_expired_unrevoked_svid_renews_as_the_same_identity() {
    let (base, handle, service) = spawn(Some(2)).await;
    let svid = enroll(&base, &service, "stayed-away").await;
    wait_past_expiry(&[&svid]).await;
    let (status, body) = renew(&base, &svid).await;
    handle.abort();

    assert_eq!(status, 200, "an expired, unrevoked SVID renews: {body}");
    assert_eq!(
        body["spiffe_id"], svid.body["spiffe_id"],
        "the same identity"
    );
    assert_eq!(body["vm_id"], svid.body["vm_id"]);
    assert_eq!(body["org_id"], svid.body["org_id"]);
    assert_ne!(body["serial_hex"], svid.body["serial_hex"], "a new serial");
    let renewed = Svid { body };
    assert!(
        renewed.not_after() > chrono::Utc::now().timestamp(),
        "the renewal is valid now"
    );
}

#[tokio::test]
#[serial(identity_lifetimes)]
async fn identity_lifetimes_a_revoked_svid_never_renews() {
    let (base, handle, service) = spawn(Some(2)).await;
    let svid = enroll(&base, &service, "revoked").await;
    let vm_id = svid.body["vm_id"].as_str().expect("vm_id").to_string();
    IssuedSvidStore::new(service.db.pool())
        .revoke_by_vm(&vm_id, chrono::Utc::now().timestamp())
        .await
        .expect("revoke the executor");
    let (unexpired, unexpired_body) = renew(&base, &svid).await;
    wait_past_expiry(&[&svid]).await;
    let (expired, expired_body) = renew(&base, &svid).await;
    handle.abort();

    assert_eq!(
        unexpired, 401,
        "a revoked SVID is refused: {unexpired_body}"
    );
    assert_eq!(unexpired_body["error"], "renewal_refused");
    assert_eq!(expired, 401, "and still once it expired: {expired_body}");
    assert_eq!(expired_body["error"], "renewal_refused");
}

#[tokio::test]
#[serial(identity_lifetimes)]
async fn identity_lifetimes_an_expired_superseded_svid_renews_nothing() {
    let (base, handle, service) = spawn(Some(3)).await;
    let first = enroll(&base, &service, "superseded").await;
    // Issuances are recorded to the second, and two in one second do not
    // supersede each other (`has_newer_unrevoked_issuance_on`); a daemon
    // renews two thirds into the lifetime, so leave a second here too.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let (status, body) = renew(&base, &first).await;
    assert_eq!(status, 200, "a live SVID renews: {body}");
    let second = Svid { body };
    wait_past_expiry(&[&first, &second]).await;
    let (stale, stale_body) = renew(&base, &first).await;
    let (current, current_body) = renew(&base, &second).await;
    handle.abort();

    assert_eq!(
        stale, 401,
        "an expired, superseded SVID renews nothing: {stale_body}"
    );
    assert_eq!(
        current, 200,
        "the identity's newest issuance renews after it expired: {current_body}"
    );
}
