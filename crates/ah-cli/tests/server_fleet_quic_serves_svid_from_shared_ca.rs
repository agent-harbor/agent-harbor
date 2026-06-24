// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC3 smoke test: the fleet QUIC server's TLS cert chains to the
//! SAME in-process [`SvidIssuer`] CA the REST `/executors/enroll`
//! endpoint hands out to in-VM enrollment daemons.
//!
//! Pre-SC3, `build_server_tls` minted a throwaway self-signed key in
//! `dev` mode. An in-VM enrollment daemon that redeemed its JWT via
//! REST therefore received a CA bundle pointing at the shared
//! `SvidIssuer`'s CA root, but the QUIC server cert chained to a
//! DIFFERENT (one-off) root — breaking the mTLS handshake.
//!
//! This test stands up a quinn server using a TLS config produced by
//! [`ah_cli::agent::access_point::build_server_tls_from_shared_issuer`]
//! and a quinn client whose trust anchor is the shared issuer's CA
//! (the exact bytes the in-VM daemon would receive via `ca_cert_pem`).
//! The client's leaf is a fresh SVID minted by the SAME issuer.
//! Handshake success proves both directions of the trust chain.
//!
//! We DO NOT spawn the `ah` binary or POST a JWT: the consolidated
//! server picks an ephemeral JWT-signing secret on every start, so a
//! cross-process mint from a test harness is not feasible. The
//! invariant we care about — that the fleet QUIC server cert chains to
//! the shared CA — is a property of the cert-derivation helper, which
//! we exercise directly here.

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use ah_cli::agent::access_point::build_server_tls_from_shared_issuer;
use ah_connectivity::install_default_crypto_provider;
use ah_identity_provider::PeerPolicy;
use ah_rest_server::enrollment::svid::SvidIssuer;
use anyhow::{Context, Result};
use quinn::{ClientConfig, Endpoint};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_fleet_quic_serves_svid_from_shared_ca() -> Result<()> {
    run_fleet_quic_shared_ca_handshake("127.0.0.1").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_fleet_quic_cert_covers_qemu_guest_gateway_name() -> Result<()> {
    run_fleet_quic_shared_ca_handshake("10.0.2.2").await
}

async fn run_fleet_quic_shared_ca_handshake(server_name: &str) -> Result<()> {
    install_default_crypto_provider();

    // (1) The shared in-process CA. In `ah server start` this is built
    //     once and threaded through both the REST stack (for SVID
    //     issuance) and `build_server_tls` (for the fleet QUIC server
    //     cert). The CA `der()` we collect here is the literal byte
    //     sequence the in-VM enrollment daemon would receive via
    //     `ca_cert_pem` on `POST /api/v1/executors/enroll`.
    let issuer = Arc::new(SvidIssuer::new_self_signed_ca(
        "SC3 fleet QUIC smoke test CA",
    ));
    let ca_cert_der = issuer.ca_cert_der();

    // (2) Build the fleet QUIC server config using the SC3 helper.
    //     With `bind_addr = Some("127.0.0.1:0")` the helper adds
    //     `127.0.0.1` to the cert's SAN list — the client below dials
    //     by literal IP, so it must be there for the rustls
    //     `ServerName` check to pass.
    let server_config =
        build_server_tls_from_shared_issuer(&issuer, Some("127.0.0.1:0"), &PeerPolicy::WebPki)
            .context("derive fleet QUIC server config from shared SvidIssuer")?;

    let server_endpoint = Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
        .context("bind quinn server endpoint")?;
    let server_addr = server_endpoint.local_addr().context("read server local_addr")?;
    let server_task = tokio::spawn(async move {
        if let Some(connecting) = server_endpoint.accept().await {
            let _ = connecting.await;
        }
    });

    // (3) Mint a client SVID via the SAME issuer — this is what the
    //     in-VM enrollment daemon would receive from `/executors/enroll`.
    let client_svid = issuer
        .issue_leaf("spiffe://ah.local/ah/executor/sc3-smoke", &[], 300)
        .context("mint client SVID")?;
    let client_cert_chain: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut client_svid.cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .context("parse client leaf cert PEM")?;
    let client_key: PrivateKeyDer<'static> =
        rustls_pemfile::private_key(&mut client_svid.key_pem.as_bytes())
            .context("parse client leaf key PEM")?
            .context("no private key in client leaf PEM")?;

    // (4) Build the quinn client config with the shared CA as the
    //     trust anchor for the server, and the client SVID as the
    //     mTLS identity.
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(ca_cert_der))
        .context("add shared-issuer CA cert to client root store")?;
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(client_cert_chain, client_key)
        .context("build rustls client config")?;
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_quic = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
        .context("convert rustls config to quic client config")?;
    let client_config = ClientConfig::new(Arc::new(client_quic));

    let mut client_endpoint =
        Endpoint::client("0.0.0.0:0".parse().unwrap()).context("bind quinn client endpoint")?;
    client_endpoint.set_default_client_config(client_config);

    // (5) Dial the loopback socket while verifying the requested TLS
    //     server name. The `10.0.2.2` case is the QEMU user-network
    //     host gateway that VM sessions place in guest-visible fleet
    //     URLs; the cert must cover it even though this test process
    //     cannot bind through a QEMU guest.
    let connecting = client_endpoint
        .connect(server_addr, server_name)
        .context("initiate QUIC connect")?;
    let connection = tokio::time::timeout(Duration::from_secs(10), connecting)
        .await
        .context("QUIC handshake timed out (server cert likely chains to a different CA)")?
        .context("QUIC handshake failed (server cert / client trust anchor mismatch)")?;

    // Handshake success is the assertion. Closing politely.
    connection.close(0u32.into(), b"smoke test done");
    drop(client_endpoint);
    server_task.abort();
    let _ = server_task.await;
    Ok(())
}
