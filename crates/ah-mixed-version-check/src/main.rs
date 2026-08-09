// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Black-box AHPR-M01 client for an exact release executor-gateway artifact.
//!
//! This binary intentionally depends only on public connectivity wire types and
//! ordinary QUIC/TLS libraries. It never links gateway implementation code,
//! opens the database, or replaces a distinct release process with an in-process
//! handler.

use std::fs::File;
use std::future::IntoFuture as _;
use std::io::BufReader;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello};
use ah_connectivity::install_default_crypto_provider;
use anyhow::{Context as _, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use quinn::{ClientConfig, Endpoint};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::time::timeout;

const MAX_ACK_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ExpectedResult {
    Authorized,
    Denied,
}

#[derive(Debug, Parser)]
#[command(about = "Exercise a distinct release executor-gateway over real mTLS QUIC")]
struct Args {
    #[arg(long)]
    gateway: SocketAddr,
    #[arg(long, default_value = "localhost")]
    server_name: String,
    #[arg(long)]
    ca_cert: PathBuf,
    #[arg(long)]
    client_cert: PathBuf,
    #[arg(long)]
    client_key: PathBuf,
    #[arg(long)]
    executor_id: String,
    #[arg(long)]
    org_id: String,
    #[arg(long, value_enum)]
    expect: ExpectedResult,
    /// Keep an authorized connection alive so the operator can observe the
    /// durable gateway claim before disconnect cleanup runs.
    #[arg(long, default_value_t = 0)]
    hold_seconds: u64,
}

fn read_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let file = File::open(path).context("open certificate file")?;
    let mut reader = BufReader::new(file);
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("parse certificate file")?;
    ensure!(!certs.is_empty(), "certificate file is empty");
    Ok(certs)
}

fn read_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let file = File::open(path).context("open private-key file")?;
    let mut reader = BufReader::new(file);
    rustls_pemfile::private_key(&mut reader)
        .context("parse private-key file")?
        .context("private-key file is empty")
}

fn client_config(args: &Args) -> Result<ClientConfig> {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    for certificate in read_certificates(&args.ca_cert)? {
        roots.add(certificate).context("add gateway CA certificate")?;
    }
    let mut tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(
            read_certificates(&args.client_cert)?,
            read_private_key(&args.client_key)?,
        )
        .context("configure executor mTLS identity")?;
    tls.alpn_protocols = vec![b"hq-29".to_vec()];
    let quic_tls = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .context("convert rustls client configuration to QUIC")?;
    Ok(ClientConfig::new(Arc::new(quic_tls)))
}

async fn read_ack(stream: &mut quinn::RecvStream) -> Result<ControlMessage> {
    let mut bytes = Vec::with_capacity(512);
    let mut chunk = [0_u8; 4096];
    loop {
        match stream.read(&mut chunk).await.context("read HelloAck")? {
            Some(0) | None => break,
            Some(length) => {
                bytes.extend_from_slice(&chunk[..length]);
                ensure!(bytes.len() <= MAX_ACK_BYTES, "HelloAck exceeds one MiB");
            }
        }
    }
    ensure!(!bytes.is_empty(), "gateway returned an empty HelloAck");
    serde_json::from_slice(&bytes).context("decode public ControlMessage HelloAck")
}

async fn run(args: Args) -> Result<()> {
    ensure!(
        !args.executor_id.is_empty(),
        "executor_id must not be empty"
    );
    ensure!(!args.org_id.is_empty(), "org_id must not be empty");

    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().expect("static client address"))?;
    endpoint.set_default_client_config(client_config(&args)?);
    let connection = timeout(
        Duration::from_secs(15),
        endpoint.connect(args.gateway, &args.server_name)?.into_future(),
    )
    .await
    .context("gateway QUIC connection timed out")?
    .context("complete gateway mTLS handshake")?;

    let (mut send, mut receive) = timeout(Duration::from_secs(15), connection.open_bi())
        .await
        .context("opening Hello stream timed out")??;
    let hello = ControlMessage::Hello(Hello::new(
        args.executor_id.clone(),
        AuthzContext::new(args.org_id.clone()),
    ));
    send.write_all(&serde_json::to_vec(&hello).context("encode Hello")?)
        .await
        .context("send Hello")?;
    send.finish().context("finish Hello send half")?;

    let response = timeout(Duration::from_secs(15), read_ack(&mut receive))
        .await
        .context("waiting for HelloAck timed out")??;
    let ControlMessage::HelloAck(ack) = response else {
        bail!("gateway response was not HelloAck");
    };
    ensure!(ack.org_id == args.org_id, "HelloAck org_id mismatch");
    match args.expect {
        ExpectedResult::Authorized => ensure!(ack.authorized, "gateway denied executor"),
        ExpectedResult::Denied => ensure!(!ack.authorized, "gateway authorized cross-org executor"),
    }
    if matches!(args.expect, ExpectedResult::Authorized) && args.hold_seconds > 0 {
        tokio::time::sleep(Duration::from_secs(args.hold_seconds)).await;
    }
    connection.close(0_u32.into(), b"AHPR-M01 probe complete");
    endpoint.wait_idle().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    run(Args::parse()).await
}
