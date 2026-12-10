// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! BI5 verification — second-stage pickup round-trip + TLS-pin
//! mismatch rejection.
//!
//! See `milestones/Cloud-VM-Bootstrap-Wire.plan.org` §BI5 and
//! `Cloud-VM-Bootstrap-Wire.md §5`.
//!
//! Tests:
//!
//! - `second_stage_round_trip_aws` — stand up a mock HTTPS server that
//!   serves `POST /api/v1/executors/bootstrap-pickup/{vm_id}` with a
//!   known [`BootstrapPayload`]. Compute the SHA-256 of the mock's TLS
//!   leaf cert DER and embed it in the [`SecondStageDescriptor`]'s
//!   pin. Drive the in-guest pickup client at the mock; assert the
//!   payload it recovers byte-equals the staged payload, and that the
//!   client presented the `Authorization: Bearer <token>` header
//!   (proof the TLS pin gate let the request through).
//!
//! - `second_stage_tls_pin_mismatch_rejected` — same mock, but the
//!   descriptor's pin is replaced with `00…00`. Assert the client
//!   returns [`ah_cloud_bootstrap::PickupError::TlsPinMismatch`] and
//!   that the mock did NOT observe a request (the bearer token never
//!   left the box).
//!
//! - `second_stage_impostor_with_pinned_leaf_rejected_tls13` /
//!   `..._tls12` — an impostor presents the genuine (public) pinned leaf
//!   certificate but signs the handshake with its own key pair of the
//!   same algorithm. The pin alone matches, so only handshake-signature
//!   verification can refuse it; assert the client fails and the mock
//!   saw no request and no bearer token (Cloud-VM-Bootstrap-Wire.md §2,
//!   §5 Stage 2).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_cloud_bootstrap::{
    BootstrapCarrier, BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    PickupError, PickupTicket, Platform, RenderContext, RenderedBootstrap, SecondStageDescriptor,
    fetch_bootstrap_payload, renderer_for, spec_for,
};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::post;
use chrono::Utc;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{
    ServerConfig as RustlsServerConfig, SupportedProtocolVersion,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};

// ---------------------------------------------------------------------------
// Sample payload — the bytes the server returns and the client recovers.
// ---------------------------------------------------------------------------

const TEST_VM_ID: &str = "ah-vm-bi5-roundtrip";
const TEST_BEARER: &str = "eyJhbGciOi.bi5.pickup.token";

fn sample_payload() -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH2example-bi5".to_string(),
        ssh_from_cidrs: vec!["203.0.113.0/24".to_string()],
        ssh_user: "operator".to_string(),
        purpose: "BI5 integration test".to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: "https://ap-bi5.example.com:4433".to_string(),
        fleet_url: None,
        server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
        server_tls_pin_sha256: "0a1b2c3d".to_string(),
        method: EnrollmentMethod::JwtToken,
        token: Some("eyJhbGciOi.bi5.enroll.token".to_string()),
        token_jti: Some("01HVZK74E8BI5".to_string()),
        token_expires_at: Some("2030-06-10T13:15:00Z".to_string()),
        iid_attestor: None,
        feature_set_hint: vec!["browser.automation".to_string(), "vm.kvm".to_string()],
    };
    BootstrapPayload::new(TEST_VM_ID, "acme", "prod", creator, enrollment)
}

// ---------------------------------------------------------------------------
// Mock HTTPS server: axum router served over tokio-rustls.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockState {
    /// JSON bytes the server returns on the happy path. Embedded as
    /// raw bytes so we exercise the same "verbatim staged payload"
    /// contract as the M13 server endpoint.
    payload_bytes: Arc<Vec<u8>>,
    /// `true` once the handler observed a request — proof the TLS pin
    /// admitted the connection AND the client sent the bearer token.
    saw_request: Arc<AtomicBool>,
    /// Last bearer token observed (useful for assertions).
    observed_bearer: Arc<tokio::sync::RwLock<Option<String>>>,
}

async fn bootstrap_pickup_handler(
    State(state): State<MockState>,
    Path(vm_id): Path<String>,
    headers: HeaderMap,
) -> (
    axum::http::StatusCode,
    [(axum::http::HeaderName, &'static str); 1],
    Vec<u8>,
) {
    assert_eq!(
        vm_id, TEST_VM_ID,
        "BI5 mock received unexpected vm_id `{vm_id}`",
    );
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(|s| s.to_string());
    *state.observed_bearer.write().await = bearer.clone();
    state.saw_request.store(true, Ordering::SeqCst);
    if bearer.as_deref() != Some(TEST_BEARER) {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            br#"{"error":"missing_token"}"#.to_vec(),
        );
    }
    (
        axum::http::StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        (*state.payload_bytes).clone(),
    )
}

/// Spawn the mock server. Returns:
///   - the bound address (so the test can build the pickup URL)
///   - the SHA-256 of the TLS leaf cert (the descriptor's pin value)
///   - the shared state (for post-condition assertions)
async fn spawn_mock_pickup_server(payload_bytes: Vec<u8>) -> (SocketAddr, [u8; 32], MockState) {
    // 1. Generate the self-signed leaf cert + key. rcgen returns the
    //    same DER bytes rustls will present on the wire, so we can
    //    fingerprint it directly.
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string(), "localhost".to_string()])
            .expect("generate self-signed cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let leaf_sha256: [u8; 32] = Sha256::digest(cert_der.as_ref()).into();

    // 2. Build the rustls server config. We use the aws-lc-rs provider
    //    so the test runs without needing to install a global one
    //    first.
    let priv_key: PrivateKeyDer<'static> = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
    let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    let _ = provider.clone().install_default();
    let mut tls_config = RustlsServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("set safe default protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("rustls server config with self-signed cert");
    // ALPN: HTTP/1.1 only — reqwest's HTTP/2 negotiation needs both
    // sides to advertise `h2`, and serving HTTP/2 over a raw
    // tokio-rustls duplex stream would be more code than is worth
    // for a unit test. HTTP/1.1 keeps the surface small.
    tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

    let (addr, state) = serve_mock_pickup(tls_config, payload_bytes).await;
    (addr, leaf_sha256, state)
}

/// Serve the mock pickup endpoint over TLS with `tls_config`. Returns the
/// bound address and the shared state (for post-condition assertions).
async fn serve_mock_pickup(
    tls_config: RustlsServerConfig,
    payload_bytes: Vec<u8>,
) -> (SocketAddr, MockState) {
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));

    // 3. Build the axum router. We share state via `with_state` so the
    //    test can read back the observed bearer + request count.
    let state = MockState {
        payload_bytes: Arc::new(payload_bytes),
        saw_request: Arc::new(AtomicBool::new(false)),
        observed_bearer: Arc::new(tokio::sync::RwLock::new(None)),
    };
    let app: Router = Router::new()
        .route(
            "/api/v1/executors/bootstrap-pickup/:vm_id",
            post(bootstrap_pickup_handler),
        )
        .with_state(state.clone());

    // 4. Bind and serve. The accept loop wraps each TCP connection
    //    in the TlsAcceptor before handing it to hyper. We use
    //    hyper-util's TokioIo + axum's `serve_connection_with_upgrades`
    //    indirectly via a one-shot per connection: axum::serve doesn't
    //    do TLS by itself.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock listener");
    let addr = listener.local_addr().expect("listener addr");

    tokio::spawn(async move {
        loop {
            let (tcp, _peer) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => continue,
            };
            let acceptor = acceptor.clone();
            let app = app.clone();
            tokio::spawn(async move {
                let tls = match acceptor.accept(tcp).await {
                    Ok(s) => s,
                    Err(_) => return, // Client's TLS pin failed — expected for the mismatch test.
                };
                let io = hyper_util::rt::TokioIo::new(tls);
                let svc = hyper::service::service_fn(move |req| {
                    let app = app.clone();
                    async move {
                        // axum::Router implements tower::Service<Request<Incoming>>;
                        // we drive it via tower::ServiceExt::oneshot.
                        use tower::ServiceExt;
                        let resp = app.oneshot(req).await.expect("router oneshot");
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    (addr, state)
}

/// Server certificate resolver of the impostor: always presents the given
/// [`CertifiedKey`], whose certificate and signing key do not match.
/// `with_single_cert` may refuse such a pair (rustls checks the key
/// against the certificate there), so the impostor goes around it.
#[derive(Debug)]
struct FixedCertResolver(Arc<CertifiedKey>);

impl ResolvesServerCert for FixedCertResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// Spawn an impostor pickup server restricted to `version`. It presents
/// the genuine leaf certificate (public: anyone who connected to the
/// real server has its DER) but holds a DIFFERENT key pair of the same
/// algorithm, with which it signs the handshake. Returns the bound
/// address, the SHA-256 of the genuine leaf (the descriptor's pin) and
/// the shared state.
async fn spawn_impostor_pickup_server(
    payload_bytes: Vec<u8>,
    version: &'static SupportedProtocolVersion,
) -> (SocketAddr, [u8; 32], MockState) {
    // The genuine server's certificate. Its private key is used only for
    // its algorithm: the impostor never has it.
    let rcgen::CertifiedKey {
        cert: genuine_cert,
        key_pair: genuine_key,
    } = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string(), "localhost".to_string()])
        .expect("generate genuine self-signed cert");
    let genuine_der: CertificateDer<'static> = genuine_cert.der().clone();
    let leaf_sha256: [u8; 32] = Sha256::digest(genuine_der.as_ref()).into();

    // The impostor's own key pair, of the same algorithm as the genuine
    // one, so the handshake negotiates a scheme the certificate allows
    // and only the signature itself is wrong.
    let impostor_key =
        rcgen::KeyPair::generate_for(genuine_key.algorithm()).expect("generate impostor key pair");
    let impostor_der: PrivateKeyDer<'static> =
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(impostor_key.serialize_der()));

    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let _ = (*provider).clone().install_default();
    let signing_key = provider
        .key_provider
        .load_private_key(impostor_der)
        .expect("load impostor signing key");
    let certified = Arc::new(CertifiedKey::new(vec![genuine_der], signing_key));
    assert!(
        certified.keys_match().is_err(),
        "the impostor's key must not match the pinned certificate"
    );

    let mut tls_config = RustlsServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[version])
        .expect("set impostor protocol version")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(FixedCertResolver(certified)));
    tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

    let (addr, state) = serve_mock_pickup(tls_config, payload_bytes).await;
    (addr, leaf_sha256, state)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// BI5 deliverable #2: per-platform threshold conformance
// ---------------------------------------------------------------------------
//
// The BI1 renderer auto-switches to a second-stage descriptor when the
// rendered payload would exceed `bootstrap_max_user_data_bytes`. The BI1
// tests verified this for AWS only; this sweep asserts the same path
// fires for EVERY bounded UserData platform that advertises
// `supports_second_stage`. The conformance check is the BI5 audit
// outcome — if a future spec edit adds a new bounded platform without
// wiring the auto-switch, this test fails.

#[test]
fn every_bounded_userdata_platform_auto_switches_above_ceiling() {
    let ticket = PickupTicket {
        pickup_url: "https://ap.example.com/api/v1/executors/bootstrap-pickup/vm-bi5".to_string(),
        pickup_token: "eyJhbGciOi.test.token".to_string(),
        pickup_token_expires_at: "2099-06-10T13:05:00Z".to_string(),
        server_tls_pin_sha256: "0a".repeat(32),
    };

    let mut tested = 0;
    for platform in Platform::ALL {
        let spec = spec_for(*platform);
        // Only audit the UserData-carrier platforms with a finite
        // ceiling AND second-stage capability — those are the rows
        // whose oversize path BI5 commits to.
        if spec.carrier != BootstrapCarrier::UserData {
            continue;
        }
        if spec.max_user_data_bytes == u32::MAX || !spec.supports_second_stage {
            continue;
        }
        tested += 1;

        // Pad until JSON-only length exceeds the ceiling; the
        // cloud-init wrap and the optional base64 inflation add to
        // the rendered size, so this is conservative.
        let mut payload = sample_payload();
        let target = spec.max_user_data_bytes as usize + 1024;
        let mut i = 0u32;
        while payload.to_json_bytes().expect("serialize").len() < target {
            payload.enrollment.feature_set_hint.push(format!(
                "padding.feature.{i:06}.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            ));
            i += 1;
        }

        let renderer = renderer_for(*platform);
        let ctx = RenderContext {
            stage_dir: None,
            pickup_ticket: Some(ticket.clone()),
            k8s_namespace: None,
            k8s_secret_name: None,
        };
        let rendered = renderer
            .render(&payload, &ctx)
            .unwrap_or_else(|e| panic!("renderer for {} failed: {e}", platform.id()));
        assert!(
            matches!(rendered, RenderedBootstrap::SecondStageDescriptor { .. }),
            "platform {} did NOT auto-switch above ceiling \
             (max_user_data_bytes = {}); BI5 deliverable #2 regression",
            platform.id(),
            spec.max_user_data_bytes
        );

        // Without a pickup ticket the same payload must hard-error
        // rather than silently emit an oversize blob.
        let no_ticket = RenderContext::default();
        let err = renderer
            .render(&payload, &no_ticket)
            .expect_err("must refuse oversize without ticket");
        let msg = err.to_string();
        assert!(
            msg.contains("pickup") || msg.contains("ceiling") || msg.contains("size"),
            "platform {}: expected oversize/ticket error, got: {msg}",
            platform.id()
        );
    }
    // AWS left this sweep by the operator decision of 2026-11-16
    // (Cloud-VM-Bootstrap-Wire.md §3): it is in band only. The other seven
    // bounded UserData platforms (GCP, Azure, OCI, Hetzner, OVH,
    // DigitalOcean, OpenStack) still switch.
    assert!(
        tested >= 7,
        "expected to sweep at least the 7 bounded UserData platforms with second stage; \
         tested {tested}"
    );
}

/// The counterpart of the sweep above: a bounded `UserData` platform that
/// does NOT advertise second stage (AWS, Cloud-VM-Bootstrap-Wire.md §3)
/// never emits a descriptor, even when the daemon offers a pickup ticket; it
/// refuses the oversize payload with `RenderError::InBandPayloadTooLarge`.
#[test]
fn in_band_only_userdata_platforms_refuse_above_ceiling_even_with_a_ticket() {
    let ticket = PickupTicket {
        pickup_url: "https://ap.example.com/api/v1/executors/bootstrap-pickup/vm-bi5".to_string(),
        pickup_token: "eyJhbGciOi.test.token".to_string(),
        pickup_token_expires_at: "2099-06-10T13:05:00Z".to_string(),
        server_tls_pin_sha256: "0a".repeat(32),
    };
    let mut tested = Vec::new();
    for platform in Platform::ALL {
        let spec = spec_for(*platform);
        if spec.carrier != BootstrapCarrier::UserData
            || spec.max_user_data_bytes == u32::MAX
            || spec.supports_second_stage
        {
            continue;
        }
        tested.push(platform.id());
        let mut payload = sample_payload();
        let mut i = 0u32;
        while ah_cloud_bootstrap::render_cloud_init_yaml(&payload).expect("render").len()
            <= spec.max_user_data_bytes as usize
        {
            payload.enrollment.feature_set_hint.push(format!("padding.feature.{i:06}"));
            i += 1;
        }
        let ctx = RenderContext {
            stage_dir: None,
            pickup_ticket: Some(ticket.clone()),
            k8s_namespace: None,
            k8s_secret_name: None,
        };
        let err = renderer_for(*platform)
            .render(&payload, &ctx)
            .expect_err("an in-band-only platform must refuse an oversize payload");
        assert!(
            matches!(
                err,
                ah_cloud_bootstrap::RenderError::InBandPayloadTooLarge { .. }
            ),
            "platform {}: expected InBandPayloadTooLarge, got {err:?}",
            platform.id()
        );
    }
    assert_eq!(
        tested,
        vec!["aws"],
        "AWS is the bounded in-band-only UserData platform"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn second_stage_round_trip_aws() {
    let staged = sample_payload();
    let staged_bytes = staged.to_json_bytes().expect("serialize sample payload");
    let (addr, leaf_pin, state) = spawn_mock_pickup_server(staged_bytes.clone()).await;

    // A descriptor as a second-stage platform's renderer emits it above its
    // ceiling (the sweep above proves the producer side); here we drive the
    // client. The test keeps its historical name, but the descriptor is not
    // AWS-specific: AWS itself is in band only since the operator decision
    // of 2026-11-16 (Cloud-VM-Bootstrap-Wire.md §3).
    let descriptor = SecondStageDescriptor::new(
        format!(
            "https://127.0.0.1:{}/api/v1/executors/bootstrap-pickup/{TEST_VM_ID}",
            addr.port()
        ),
        TEST_BEARER,
        "2099-06-10T13:05:00Z",
        hex::encode(leaf_pin),
    );

    let recovered = fetch_bootstrap_payload(&descriptor, Utc::now())
        .await
        .expect("pickup client must succeed against a matching TLS pin");

    assert_eq!(
        recovered, staged,
        "recovered payload must byte-equal the staged payload"
    );
    assert!(
        state.saw_request.load(Ordering::SeqCst),
        "the mock server should have observed the pickup request"
    );
    assert_eq!(
        state.observed_bearer.read().await.as_deref(),
        Some(TEST_BEARER),
        "the pickup client must present the Bearer token from the descriptor"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn second_stage_tls_pin_mismatch_rejected() {
    let staged = sample_payload();
    let staged_bytes = staged.to_json_bytes().expect("serialize sample payload");
    let (addr, _real_pin, state) = spawn_mock_pickup_server(staged_bytes).await;

    // Replace the descriptor's pin with all-zeros: the cert presented
    // by the mock CANNOT possibly hash to this, so the
    // PinnedCertVerifier MUST reject the handshake before the bearer
    // token leaves the client.
    let descriptor = SecondStageDescriptor::new(
        format!(
            "https://127.0.0.1:{}/api/v1/executors/bootstrap-pickup/{TEST_VM_ID}",
            addr.port()
        ),
        TEST_BEARER,
        "2099-06-10T13:05:00Z",
        "00".repeat(32),
    );

    let err = fetch_bootstrap_payload(&descriptor, Utc::now())
        .await
        .expect_err("pickup client must reject mismatched TLS pin");

    // The error variant is the contract — and its Display form is
    // exactly `tls pin mismatch` (BI5 plan-org §Verification).
    assert!(
        matches!(err, PickupError::TlsPinMismatch),
        "expected TlsPinMismatch, got {err:?}"
    );
    let rendered = format!("{err}");
    assert!(
        rendered.contains("tls pin mismatch"),
        "expected the literal 'tls pin mismatch' in error Display; got: {rendered:?}"
    );

    // Give the mock a brief grace period to NOT observe a request.
    // (The TLS handshake never completes, so no request body lands on
    // the axum side; but we want to rule out a race.)
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !state.saw_request.load(Ordering::SeqCst),
        "the bearer token MUST NOT reach the server when the TLS pin mismatches"
    );
    assert!(
        state.observed_bearer.read().await.is_none(),
        "the bearer token MUST NOT be visible to the server when the TLS pin mismatches"
    );
}

/// Drive the pickup client at an impostor that presents the pinned leaf
/// with a key it does not belong to, restricted to `version`, and assert
/// the bearer token never reaches it (Cloud-VM-Bootstrap-Wire.md §2: the
/// pin defends against an attacker who controls DNS or the path; §5
/// Stage 2: the pin is checked before the bearer token is sent).
async fn assert_impostor_with_pinned_leaf_rejected(version: &'static SupportedProtocolVersion) {
    let staged_bytes = sample_payload().to_json_bytes().expect("serialize sample payload");
    let (addr, genuine_pin, state) = spawn_impostor_pickup_server(staged_bytes, version).await;

    // The descriptor carries the GENUINE pin: the leaf the impostor
    // presents hashes to it, so the pin comparison alone admits it.
    let descriptor = SecondStageDescriptor::new(
        format!(
            "https://127.0.0.1:{}/api/v1/executors/bootstrap-pickup/{TEST_VM_ID}",
            addr.port()
        ),
        TEST_BEARER,
        "2099-06-10T13:05:00Z",
        hex::encode(genuine_pin),
    );

    let result = fetch_bootstrap_payload(&descriptor, Utc::now()).await;
    assert!(
        result.is_err(),
        "{version:?}: the pickup client must refuse a server that presents the pinned leaf \
         without holding its private key; it accepted the payload {result:?}"
    );

    // Same grace period as the mismatch test, to rule out a race.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !state.saw_request.load(Ordering::SeqCst),
        "{version:?}: the impostor must not observe a pickup request"
    );
    assert!(
        state.observed_bearer.read().await.is_none(),
        "{version:?}: the bearer token MUST NOT reach a server that cannot prove possession \
         of the pinned certificate's key"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn second_stage_impostor_with_pinned_leaf_rejected_tls13() {
    assert_impostor_with_pinned_leaf_rejected(&tokio_rustls::rustls::version::TLS13).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn second_stage_impostor_with_pinned_leaf_rejected_tls12() {
    assert_impostor_with_pinned_leaf_rejected(&tokio_rustls::rustls::version::TLS12).await;
}
