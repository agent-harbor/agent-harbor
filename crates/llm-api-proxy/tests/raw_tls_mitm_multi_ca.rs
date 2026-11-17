// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-host CA selection (decision Q113, `specs/Remote-LLM-Proxy-Trust.md`
//! § Per-host CA selection): [`TlsMitmProxy::bind_with_cas`] resolves its
//! leaf certificate per connection among several CAs, rather than one CA
//! for every routed host.
//!
//! These tests only exercise the TLS handshake (never a real HTTP request,
//! never a real upstream): each case connects a bare `rustls` client,
//! trusting exactly one root, to the bound listener with a chosen SNI, and
//! checks whether the handshake succeeds or is refused. No real network
//! host is ever contacted — fixture CAs, loopback sockets and made-up
//! hostnames throughout.

use std::collections::HashMap;

use llm_api_proxy::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy};
use llm_api_proxy::remote::ca::{DEFAULT_CA_VALIDITY_DAYS, generate, generate_scoped};
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName},
    },
};

/// A fake, never-dialed upstream base URL: these tests never forward a
/// request past the TLS handshake.
const NEVER_DIALED: &str = "https://127.0.0.1:1";

fn route() -> MitmRoute {
    MitmRoute {
        upstream_base_url: NEVER_DIALED.to_string(),
        custom_backend_base_url: None,
    }
}

/// Attempt a TLS handshake for `sni` against `addr`, trusting only
/// `trusted_der` as a root. `Ok(())` on a completed handshake (whatever the
/// certificate's identity, since the root given is the only thing checked
/// here); `Err` when the handshake fails — in particular when the listener
/// has no certificate at all for `sni` (decision Q113's fail-closed case).
async fn try_handshake(
    addr: std::net::SocketAddr,
    sni: &str,
    trusted_der: &[u8],
) -> Result<(), String> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(trusted_der.to_vec()))
        .map_err(|e| format!("add root: {e}"))?;
    let client_config =
        ClientConfig::builder_with_provider(std::sync::Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("protocol versions: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    let connector = TlsConnector::from(std::sync::Arc::new(client_config));
    let server_name =
        ServerName::try_from(sni.to_string()).map_err(|e| format!("server name: {e}"))?;
    let tcp = TcpStream::connect(addr).await.map_err(|e| format!("tcp connect: {e}"))?;
    connector
        .connect(server_name, tcp)
        .await
        .map(|_| ())
        .map_err(|e| format!("tls: {e}"))
}

/// Builds a listener with a real fleet CA (scoped exactly like the
/// production fleet CA, [`generate`]) and a second CA scoped only to agy's
/// Unleash host ([`generate_scoped`] over
/// `ah_domain_types::remote_proxy_second_ca_hosts`), routing a real
/// fleet-covered host, agy's Unleash host, and one unrelated host that
/// neither CA covers.
async fn bind_multi_ca_listener() -> (TlsMitmProxy, Vec<u8>, Vec<u8>) {
    let fleet_ca = generate("fleet-ca-multi-ca-test", &[]).expect("generate fleet CA");
    let second_hosts: Vec<&str> = ah_domain_types::remote_proxy_second_ca_hosts().collect();
    let agy_ca = generate_scoped(
        "agy-ca-multi-ca-test",
        &second_hosts,
        &[],
        DEFAULT_CA_VALIDITY_DAYS,
    )
    .expect("generate agy CA");

    let routes = HashMap::from([
        ("api.anthropic.com".to_string(), route()),
        (
            ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST.to_string(),
            route(),
        ),
        ("unrelated.example.test".to_string(), route()),
    ]);

    let mitm = TlsMitmProxy::bind_with_cas(
        TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
            ca_cert_path: std::path::PathBuf::new(),
            ca_key_path: std::path::PathBuf::new(),
            routes,
            upstream_ca_cert_path: None,
            enable_http2: false,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        },
        &[
            (fleet_ca.cert_pem.clone(), fleet_ca.key_pem.clone()),
            (agy_ca.cert_pem.clone(), agy_ca.key_pem.clone()),
        ],
    )
    .await
    .expect("bind multi-CA mitm");
    (mitm, fleet_ca.cert_der, agy_ca.cert_der)
}

/// (a) No regression: a fleet-covered host still gets signed by the fleet
/// CA exactly as the single-CA path always did.
#[tokio::test]
async fn fleet_covered_host_still_signed_by_fleet_ca() {
    let (mitm, fleet_ca_der, _agy_ca_der) = bind_multi_ca_listener().await;
    let addr = mitm.local_addr().expect("addr");
    tokio::spawn(mitm.run());

    try_handshake(addr, "api.anthropic.com", &fleet_ca_der)
        .await
        .expect("fleet CA signs for the fleet-covered host");
}

/// (b) agy's Unleash host gets signed by the new, narrowly-scoped CA, not
/// the fleet CA.
#[tokio::test]
async fn agy_unleash_host_signed_by_second_ca_not_fleet_ca() {
    let (mitm, fleet_ca_der, agy_ca_der) = bind_multi_ca_listener().await;
    let addr = mitm.local_addr().expect("addr");
    tokio::spawn(mitm.run());

    try_handshake(
        addr,
        ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST,
        &agy_ca_der,
    )
    .await
    .expect("the second CA signs for agy's Unleash host");

    // A client that trusts only the fleet CA refuses that same connection:
    // the leaf for agy's Unleash host was never signed by it.
    let refused = try_handshake(
        addr,
        ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST,
        &fleet_ca_der,
    )
    .await;
    assert!(
        refused.is_err(),
        "a client trusting only the fleet CA must not accept agy's Unleash host's certificate"
    );
}

/// Symmetric to (b): the fleet CA's own host must not be acceptable to a
/// client that trusts only the second, agy-scoped CA — each CA's blast
/// radius stays confined to its own host(s).
#[tokio::test]
async fn second_ca_does_not_cover_fleet_hosts() {
    let (mitm, _fleet_ca_der, agy_ca_der) = bind_multi_ca_listener().await;
    let addr = mitm.local_addr().expect("addr");
    tokio::spawn(mitm.run());

    let refused = try_handshake(addr, "api.anthropic.com", &agy_ca_der).await;
    assert!(
        refused.is_err(),
        "a client trusting only the second CA must not accept the fleet-covered host's \
         certificate"
    );
}

/// (c) A host that matches neither CA's constraints is refused outright —
/// fails closed — rather than being signed by either CA (even though it IS
/// in the listener's route table, so it would be forwarded if TLS
/// terminated).
#[tokio::test]
async fn unrelated_host_is_refused_by_both_cas_fail_closed() {
    let (mitm, fleet_ca_der, agy_ca_der) = bind_multi_ca_listener().await;
    let addr = mitm.local_addr().expect("addr");
    tokio::spawn(mitm.run());

    for (label, trusted) in [("fleet", &fleet_ca_der), ("agy", &agy_ca_der)] {
        let result = try_handshake(addr, "unrelated.example.test", trusted).await;
        assert!(
            result.is_err(),
            "a host outside both CAs' scope must fail closed (trusting {label} CA)"
        );
    }
}
