// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use ah_connectivity::control_messages::{ControlMessage, HelloAck};
use anyhow::{Context, Result};
use chrono::Utc;
use quinn::{Endpoint, ServerConfig};
use rcgen::{BasicConstraints, CertificateParams, CertifiedKey, DnType, IsCa, SanType};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use std::fs::File;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::timeout;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

type SharedLog = Arc<Mutex<File>>;

fn log_line(log: &SharedLog, line: &str) {
    if let Ok(mut file) = log.lock() {
        let _ = writeln!(file, "{line}");
    }
}

fn create_log_file() -> Result<(SharedLog, PathBuf, File)> {
    let temp_file = NamedTempFile::new().context("create log file")?;
    let (file, path) = temp_file.keep().map_err(|e| anyhow::anyhow!("keep log file: {e}"))?;
    let log = Arc::new(Mutex::new(file.try_clone().context("clone log file")?));
    Ok((log, path, file))
}

fn generate_ca() -> CertifiedKey {
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("failed to create CA params");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name.push(DnType::CommonName, "Exec Test CA");

    let key_pair = rcgen::KeyPair::generate().expect("failed to generate CA key");
    let cert = params.self_signed(&key_pair).expect("failed to self-sign CA");

    CertifiedKey { cert, key_pair }
}

fn generate_leaf(ca: &CertifiedKey, dns_sans: &[&str]) -> CertifiedKey {
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("failed to create leaf params");
    params.subject_alt_names = dns_sans
        .iter()
        .map(|dns| SanType::DnsName((*dns).try_into().expect("dns name")))
        .collect();
    params.distinguished_name.push(DnType::CommonName, "Exec Test Leaf");

    let key_pair = rcgen::KeyPair::generate().expect("failed to generate leaf key");
    let cert = params
        .signed_by(&key_pair, &ca.cert, &ca.key_pair)
        .expect("failed to sign leaf");

    CertifiedKey { cert, key_pair }
}

fn build_server_config(server: &CertifiedKey, ca: &CertifiedKey) -> Result<ServerConfig> {
    ah_connectivity::install_default_crypto_provider();

    let server_der: CertificateDer<'static> = server.cert.der().clone().into();
    let server_key =
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server.key_pair.serialize_der()));

    let mut client_roots = RootCertStore::empty();
    client_roots.add(ca.cert.der().clone()).context("add CA to client roots")?;
    let client_verifier = WebPkiClientVerifier::builder(Arc::new(client_roots))
        .build()
        .context("build client verifier")?;

    let mut server_crypto = rustls::ServerConfig::builder()
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(vec![server_der], server_key)
        .context("build server config")?;
    server_crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    Ok(ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)
            .context("build QUIC server config")?,
    )))
}

fn write_exec_script(dir: &Path, client: &CertifiedKey, ca: &CertifiedKey) -> Result<PathBuf> {
    let cert_path = dir.join("client.pem");
    let key_path = dir.join("client-key.pem");
    let ca_path = dir.join("ca.pem");

    std::fs::write(&cert_path, client.cert.pem()).context("write client cert")?;
    std::fs::write(&key_path, client.key_pair.serialize_pem()).context("write client key")?;
    std::fs::write(&ca_path, ca.cert.pem()).context("write CA cert")?;

    let script_path = dir.join("exec-identity.sh");
    let script = format!(
        "#!/bin/sh\nset -eu\ncat '{}' '{}' '{}'\n",
        cert_path.display(),
        key_path.display(),
        ca_path.display()
    );
    std::fs::write(&script_path, script).context("write exec script")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script_path)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(&script_path, perms)?;
    }

    Ok(script_path)
}

struct TestAccessPoint {
    endpoint: Endpoint,
    addr: SocketAddr,
    enrolled_tx: Arc<Mutex<Option<oneshot::Sender<String>>>>,
    log: SharedLog,
}

impl TestAccessPoint {
    fn new(
        server_config: ServerConfig,
        log: SharedLog,
    ) -> Result<(Self, oneshot::Receiver<String>)> {
        let endpoint = Endpoint::server(server_config, "127.0.0.1:0".parse()?)
            .context("bind QUIC endpoint")?;
        let addr = endpoint.local_addr().context("get QUIC addr")?;
        let (tx, rx) = oneshot::channel();
        Ok((
            Self {
                endpoint,
                addr,
                enrolled_tx: Arc::new(Mutex::new(Some(tx))),
                log,
            },
            rx,
        ))
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    async fn run(self, mut shutdown: oneshot::Receiver<()>) -> Result<()> {
        loop {
            tokio::select! {
                Some(connecting) = self.endpoint.accept() => {
                    let enrolled_tx = self.enrolled_tx.clone();
                    let log = self.log.clone();
                    tokio::spawn(async move {
                        let log_for_task = log.clone();
                        if let Err(err) = handle_connection(connecting, enrolled_tx, log_for_task).await
                        {
                            log_line(&log, &format!("access point connection error: {err}"));
                        }
                    });
                }
                _ = &mut shutdown => {
                    break;
                }
            }
        }

        self.endpoint.close(0u32.into(), b"shutdown");
        Ok(())
    }
}

async fn handle_connection(
    connecting: quinn::Incoming,
    enrolled_tx: Arc<Mutex<Option<oneshot::Sender<String>>>>,
    log: SharedLog,
) -> Result<()> {
    let connection = connecting.await.context("accept connection")?;
    let (mut send, mut recv) = connection.accept_bi().await.context("accept control stream")?;

    let hello = read_control_message(&mut recv, Duration::from_secs(5)).await?;
    let hello = match hello {
        ControlMessage::Hello(msg) => msg,
        other => anyhow::bail!("expected Hello, got {:?}", std::mem::discriminant(&other)),
    };

    let ack = ControlMessage::HelloAck(HelloAck {
        tenant_id: hello.authz_context.tenant_id.clone(),
        authorized: true,
        message: Some("welcome".to_string()),
        authorized_at: Utc::now(),
    });

    send_control_message(&mut send, ack).await?;

    if let Ok(mut guard) = enrolled_tx.lock() {
        if let Some(tx) = guard.take() {
            let _ = tx.send(hello.executor_id.clone());
        }
    }

    log_line(&log, &format!("received Hello from {}", hello.executor_id));

    loop {
        match recv.read(&mut [0u8; 128]).await {
            Ok(Some(_)) => {}
            _ => break,
        }
    }

    Ok(())
}

async fn read_control_message(
    recv: &mut quinn::RecvStream,
    timeout_duration: Duration,
) -> Result<ControlMessage> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    let read_fut = async {
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(0)) => break,
                Ok(Some(n)) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&buf) {
                        return Ok(msg);
                    }
                    if buf.len() > 64 * 1024 {
                        anyhow::bail!("control message too large");
                    }
                }
                Ok(None) => break,
                Err(err) => anyhow::bail!("read error: {err}"),
            }
        }

        if buf.is_empty() {
            anyhow::bail!("empty control message");
        }

        serde_json::from_slice(&buf).context("parse control message")
    };

    timeout(timeout_duration, read_fut).await.context("control message timeout")?
}

async fn send_control_message(send: &mut quinn::SendStream, message: ControlMessage) -> Result<()> {
    let json = serde_json::to_vec(&message).context("serialize control message")?;
    send.write_all(&json).await.context("write control message")?;
    send.flush().await.context("flush control message")?;
    let _ = send.finish();
    Ok(())
}

#[tokio::test]
async fn e2e_exec_enrollment_with_script() -> Result<()> {
    let (log, log_path, log_file) = create_log_file()?;
    let result = async {
        let ca = generate_ca();
        let server = generate_leaf(&ca, &["localhost"]);
        let client = generate_leaf(&ca, &["executor.local"]);

        let server_config = build_server_config(&server, &ca)?;
        let (access_point, enrolled_rx) = TestAccessPoint::new(server_config, log.clone())?;
        let ap_addr = access_point.addr();

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let ap_handle = tokio::spawn(async move { access_point.run(shutdown_rx).await });

        let temp_dir = tempfile::tempdir().context("create temp dir")?;
        let script_path = write_exec_script(temp_dir.path(), &client, &ca)?;

        let ah_bin = assert_cmd::cargo::cargo_bin!("ah");
        log_line(&log, &format!("starting ah from {}", ah_bin.display()));

        let mut cmd = Command::new(ah_bin);
        cmd.arg("agent")
            .arg("enroll")
            .arg("--remote-server")
            .arg(format!("https://localhost:{}", ap_addr.port()))
            .arg("--identity")
            .arg("exec")
            .arg("--exec-command")
            .arg(script_path)
            .arg("--heartbeat-interval")
            .arg("5")
            .stdout(Stdio::from(
                log_file.try_clone().context("clone log stdout")?,
            ))
            .stderr(Stdio::from(
                log_file.try_clone().context("clone log stderr")?,
            ));

        let mut child = cmd.spawn().context("spawn ah agent enroll")?;

        let enrolled_id =
            timeout(TEST_TIMEOUT, enrolled_rx).await.context("waiting for enrollment")??;
        log_line(&log, &format!("enrollment received for {enrolled_id}"));

        child.kill().await.context("terminate ah agent enroll")?;
        let _ = child.wait().await;

        let _ = shutdown_tx.send(());
        let _ = ap_handle.await;

        Ok(())
    }
    .await;

    if let Err(err) = result {
        let size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "exec enrollment test failed; log file: {} ({} bytes)",
            log_path.display(),
            size
        );
        return Err(err);
    }

    Ok(())
}
