// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end test for SSH-over-CONNECT command dispatch and result aggregation.
//!
//! This test validates the M4.5 milestone: "Run-Everywhere with Real Sync + Exec"
//! by verifying that commands can be dispatched to multiple executors through the
//! SSH-over-CONNECT tunnel and results are properly aggregated.
//!
//! # Test Architecture
//!
//! The test runs entirely in-process using async tasks:

// Test code is allowed to use println!/eprintln! per Logging Guidelines
#![allow(clippy::disallowed_methods)]
//! - Access point QUIC service handles executor enrollment
//! - Access point HTTP CONNECT service handles SSH tunneling
//! - Multiple executor tasks enroll and handle tunnel requests
//! - Mock command execution service on each executor handles command dispatch
//! - Controller dispatches commands and aggregates results
//!
//! # Protocol Flow Tested
//!
//! ```text
//! Controller          HTTP CONNECT Service      Access Point       Executor            Mock Exec Service
//!    |                       |                      |                 |                       |
//!    |--- HTTP CONNECT ----->|                      |                 |                       |
//!    |                       |--- OpenTunnel ------>|                 |                       |
//!    |                       |                      |--- QUIC stream ->|                      |
//!    |                       |                      |                 |--- TCP connect ------>|
//!    |                       |                      |                 |<-- connected ---------|
//!    |                       |<-- TunnelReady ------|                 |                       |
//!    |<-- 200 Connected -----|                      |                 |                       |
//!    |                       |                      |                 |                       |
//!    |========== bidirectional command/response data flow ==========>|                       |
//!    |                       |                      |                 |<===== command =======>|
//!    |                       |                      |                 |<===== response ======>|
//! ```
//!
//! # Verification Criteria (M4.5)
//!
//! - [x] E2E test: `followers_run_real_sync_exec` - dispatch commands, aggregate results
//! - [x] Partial failure: one executor fails -> aggregate non-zero, other results preserved

#![cfg(unix)]
// Allow eprintln for test debugging output
#![allow(clippy::print_stderr)]
// Allow while-true loops for test server event loops
#![allow(clippy::while_let_loop)]

use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello, OpenTunnel};
use ah_connectivity::install_default_crypto_provider;
use anyhow::{Context, Result};
use chrono::Utc;
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rcgen::generate_simple_self_signed;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, oneshot};
use tokio::time::timeout;

// =============================================================================
// Test Constants
// =============================================================================

/// Default timeout for async operations in tests.
const TEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Default tenant ID for test scenarios (matches ah-followerd default).
const TEST_TENANT_ID: &str = "00000000-0000-0000-0000-000000000000";

// =============================================================================
// Enrolled Executor Registry
// =============================================================================

/// Information about an enrolled executor in the test registry.
#[derive(Debug, Clone)]
struct TestEnrolledExecutor {
    executor_id: String,
    #[allow(dead_code)]
    tenant_id: String,
    #[allow(dead_code)]
    labels: HashMap<String, String>,
    connection: quinn::Connection,
}

/// Thread-safe registry for enrolled executors.
#[derive(Clone, Default)]
struct TestExecutorRegistry {
    executors: Arc<RwLock<HashMap<String, TestEnrolledExecutor>>>,
}

impl TestExecutorRegistry {
    fn new() -> Self {
        Self {
            executors: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn add(&self, executor: TestEnrolledExecutor) {
        let mut executors = self.executors.write().await;
        executors.insert(executor.executor_id.clone(), executor);
    }

    async fn get(&self, executor_id: &str) -> Option<TestEnrolledExecutor> {
        let executors = self.executors.read().await;
        executors.get(executor_id).cloned()
    }

    #[allow(dead_code)]
    async fn list(&self) -> Vec<TestEnrolledExecutor> {
        let executors = self.executors.read().await;
        executors.values().cloned().collect()
    }

    async fn count(&self) -> usize {
        let executors = self.executors.read().await;
        executors.len()
    }

    /// Poll until at least `expected` executors are enrolled, or the deadline
    /// elapses. Enrollment happens asynchronously across spawned tasks, so on a
    /// loaded machine it can take well beyond a fixed sleep. Returns the final
    /// observed count so callers can assert against it.
    async fn wait_for_enrollment(&self, expected: usize, deadline: Duration) -> usize {
        let start = std::time::Instant::now();
        loop {
            let count = self.count().await;
            if count >= expected || start.elapsed() >= deadline {
                return count;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

// =============================================================================
// TLS/QUIC Configuration Helpers
// =============================================================================

/// Generate a self-signed TLS certificate and server configuration for QUIC.
fn gen_test_server_config() -> (ServerConfig, CertificateDer<'static>) {
    install_default_crypto_provider();

    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["test.fleet".into()])
            .expect("certificate generation should not fail");

    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("server config with self-signed cert should not fail");

    crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    let server_config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
            .expect("QUIC server config should not fail"),
    ));

    (server_config, cert_der)
}

/// Generate a client configuration that trusts the given server certificate.
fn gen_test_client_config(server_cert: CertificateDer<'static>) -> ClientConfig {
    install_default_crypto_provider();

    let mut roots = RootCertStore::empty();
    roots.add(server_cert).expect("add server cert to roots");

    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();

    crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    let client_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
        .expect("QUIC client config should not fail");

    ClientConfig::new(Arc::new(client_crypto))
}

// =============================================================================
// Test Access Point (QUIC Fleet Service)
// =============================================================================

/// A minimal test access point that handles executor enrollment.
struct TestAccessPoint {
    endpoint: Endpoint,
    registry: TestExecutorRegistry,
    local_addr: SocketAddr,
    expected_tenant_id: String,
    server_cert: CertificateDer<'static>,
}

impl TestAccessPoint {
    async fn new(expected_tenant_id: &str) -> Result<Self> {
        let (server_config, cert) = gen_test_server_config();

        let listen_addr: SocketAddr = "127.0.0.1:0".parse()?;
        let endpoint =
            Endpoint::server(server_config, listen_addr).context("bind QUIC endpoint")?;

        let local_addr = endpoint.local_addr()?;

        Ok(Self {
            endpoint,
            registry: TestExecutorRegistry::new(),
            local_addr,
            expected_tenant_id: expected_tenant_id.to_string(),
            server_cert: cert,
        })
    }

    fn server_cert(&self) -> CertificateDer<'static> {
        self.server_cert.clone()
    }

    fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    fn registry(&self) -> TestExecutorRegistry {
        self.registry.clone()
    }

    async fn run(self, mut shutdown: oneshot::Receiver<()>) -> Result<()> {
        loop {
            tokio::select! {
                Some(connecting) = self.endpoint.accept() => {
                    let registry = self.registry.clone();
                    let expected_tenant = self.expected_tenant_id.clone();

                    tokio::spawn(async move {
                        if let Err(err) = handle_test_executor_connection(
                            connecting,
                            registry,
                            &expected_tenant,
                        ).await {
                            eprintln!("Executor connection error: {}", err);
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

/// Handle a single executor connection in the test access point.
async fn handle_test_executor_connection(
    connecting: quinn::Incoming,
    registry: TestExecutorRegistry,
    expected_tenant_id: &str,
) -> Result<()> {
    let connection = connecting.await.context("accept connection")?;

    // Accept the control stream
    let (mut send, mut recv) = connection.accept_bi().await.context("accept control stream")?;

    // Read Hello message
    let hello_bytes = read_control_message_bytes(&mut recv).await?;
    let hello_msg: ControlMessage =
        serde_json::from_slice(&hello_bytes).context("parse Hello message")?;

    let hello = match hello_msg {
        ControlMessage::Hello(h) => h,
        other => anyhow::bail!("expected Hello, got {:?}", std::mem::discriminant(&other)),
    };

    // Validate tenant
    if hello.authz_context.tenant_id != expected_tenant_id {
        let nack = ControlMessage::HelloAck(ah_connectivity::control_messages::HelloAck {
            tenant_id: hello.authz_context.tenant_id.clone(),
            authorized: false,
            message: Some("tenant mismatch".to_string()),
            authorized_at: Utc::now(),
        });
        send_control_message(&mut send, &nack).await?;
        let _ = send.finish();
        tokio::time::sleep(Duration::from_millis(50)).await;
        anyhow::bail!("tenant mismatch");
    }

    // Create enrolled executor entry
    let executor = TestEnrolledExecutor {
        executor_id: hello.executor_id.clone(),
        tenant_id: hello.authz_context.tenant_id.clone(),
        labels: hello.labels.clone(),
        connection: connection.clone(),
    };

    // Send HelloAck
    let ack = ControlMessage::HelloAck(ah_connectivity::control_messages::HelloAck {
        tenant_id: expected_tenant_id.to_string(),
        authorized: true,
        message: Some("Welcome to the test fleet".to_string()),
        authorized_at: Utc::now(),
    });
    send_control_message(&mut send, &ack).await?;

    // Add to registry
    registry.add(executor).await;

    // Keep connection alive until it closes
    loop {
        match read_control_message_bytes(&mut recv).await {
            Ok(_) => {
                // Process message (heartbeat, goodbye, etc.)
            }
            Err(_) => {
                break;
            }
        }
    }

    Ok(())
}

// =============================================================================
// Test HTTP CONNECT Service
// =============================================================================

/// A minimal HTTP CONNECT proxy service for testing.
struct TestHttpConnectService {
    listener: TcpListener,
    registry: TestExecutorRegistry,
    local_addr: SocketAddr,
}

impl TestHttpConnectService {
    async fn new(registry: TestExecutorRegistry) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = listener.local_addr()?;

        Ok(Self {
            listener,
            registry,
            local_addr,
        })
    }

    fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    async fn run(self, mut shutdown: oneshot::Receiver<()>) -> Result<()> {
        loop {
            tokio::select! {
                Ok((stream, _)) = self.listener.accept() => {
                    let registry = self.registry.clone();
                    tokio::spawn(async move {
                        if let Err(err) = handle_test_http_connect(stream, registry).await {
                            eprintln!("HTTP CONNECT error: {}", err);
                        }
                    });
                }
                _ = &mut shutdown => {
                    break;
                }
            }
        }

        Ok(())
    }
}

/// Handle an HTTP CONNECT request in the test service.
async fn handle_test_http_connect(
    mut stream: TcpStream,
    registry: TestExecutorRegistry,
) -> Result<()> {
    // Read the HTTP request
    let mut reader = BufReader::new(&mut stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).await?;

    // Parse CONNECT request: "CONNECT host:port HTTP/1.1"
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 || parts[0] != "CONNECT" {
        stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await?;
        anyhow::bail!("invalid request: {}", request_line);
    }

    // Parse authority (host:port)
    let authority = parts[1];
    let (host, port) = parse_authority(authority)?;

    // Skip remaining headers
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).await?;
        if header.trim().is_empty() {
            break;
        }
    }

    // Look up executor
    let executor = registry.get(&host).await;
    let executor = match executor {
        Some(e) => e,
        None => {
            let response = format!(
                "HTTP/1.1 502 Bad Gateway\r\n\
                 Content-Type: text/plain\r\n\
                 Content-Length: {}\r\n\
                 \r\n\
                 Executor not found: {}",
                21 + host.len(),
                host
            );
            stream.write_all(response.as_bytes()).await?;
            anyhow::bail!("executor not found: {}", host);
        }
    };

    // Open tunnel stream to executor
    let (mut quic_send, mut quic_recv) =
        executor.connection.open_bi().await.context("open tunnel stream")?;

    // Send OpenTunnel request
    let open_tunnel = OpenTunnel::new("127.0.0.1", port).with_reason("test-command");
    let tunnel_msg = ControlMessage::OpenTunnel(open_tunnel);
    let tunnel_json = serde_json::to_vec(&tunnel_msg)?;
    quic_send.write_all(&tunnel_json).await?;
    quic_send.flush().await?;

    // Read response from executor
    let response_bytes = read_tunnel_response_bytes(&mut quic_recv).await?;
    let response_msg: ControlMessage = serde_json::from_slice(&response_bytes)?;

    match response_msg {
        ControlMessage::TunnelReady(_ready) => {
            // Send HTTP 200 to client
            stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;

            // Bridge connections
            let (tcp_read, tcp_write) = stream.into_split();
            bridge_test_streams(tcp_read, tcp_write, quic_recv, quic_send).await?;
        }
        ControlMessage::TunnelError(err) => {
            let body = format!("Tunnel failed: {}", err.reason);
            let response = format!(
                "HTTP/1.1 502 Bad Gateway\r\n\
                 Content-Type: text/plain\r\n\
                 Content-Length: {}\r\n\
                 \r\n\
                 {}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await?;
            anyhow::bail!("tunnel rejected: {}", err.reason);
        }
        other => {
            stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await?;
            anyhow::bail!("unexpected response: {:?}", std::mem::discriminant(&other));
        }
    }

    Ok(())
}

fn parse_authority(authority: &str) -> Result<(String, u16)> {
    if let Some(colon_pos) = authority.rfind(':') {
        let host = &authority[..colon_pos];
        let port_str = &authority[colon_pos + 1..];
        let port = port_str.parse().context("invalid port")?;
        Ok((host.to_string(), port))
    } else {
        Ok((authority.to_string(), 22))
    }
}

/// Bridge TCP and QUIC streams for tunnel data transfer.
async fn bridge_test_streams(
    tcp_read: tokio::net::tcp::OwnedReadHalf,
    mut tcp_write: tokio::net::tcp::OwnedWriteHalf,
    mut quic_read: quinn::RecvStream,
    mut quic_write: quinn::SendStream,
) -> Result<()> {
    let mut tcp_read = tokio::io::BufReader::new(tcp_read);

    let tcp_to_quic = async {
        let mut buf = [0u8; 4096];
        loop {
            let n = tcp_read.read(&mut buf).await?;
            if n == 0 {
                let _ = quic_write.finish();
                break;
            }
            quic_write.write_all(&buf[..n]).await?;
            quic_write.flush().await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let quic_to_tcp = async {
        let mut buf = [0u8; 4096];
        loop {
            match quic_read.read(&mut buf).await {
                Ok(Some(n)) if n > 0 => {
                    tcp_write.write_all(&buf[..n]).await?;
                    tcp_write.flush().await?;
                }
                _ => {
                    let _ = tcp_write.shutdown().await;
                    break;
                }
            }
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = tokio::join!(tcp_to_quic, quic_to_tcp);
    Ok(())
}

// =============================================================================
// Test Executor with Command Execution
// =============================================================================

/// Configuration for a test executor.
struct ExecutorConfig {
    executor_id: String,
    tenant_id: String,
    /// Simulated exit code for commands (0 = success, non-zero = failure)
    simulated_exit_code: Arc<AtomicI32>,
    /// Custom response prefix for identifying executor in output
    response_prefix: String,
}

/// A test executor that enrolls and handles tunnel requests with command execution.
struct TestExecutor {
    endpoint: Endpoint,
    config: ExecutorConfig,
}

impl TestExecutor {
    fn new(
        executor_id: &str,
        tenant_id: &str,
        server_cert: CertificateDer<'static>,
        simulated_exit_code: i32,
    ) -> Result<Self> {
        let client_config = gen_test_client_config(server_cert);

        let client_addr: SocketAddr = "127.0.0.1:0".parse()?;
        let mut endpoint = Endpoint::client(client_addr)?;
        endpoint.set_default_client_config(client_config);

        Ok(Self {
            endpoint,
            config: ExecutorConfig {
                executor_id: executor_id.to_string(),
                tenant_id: tenant_id.to_string(),
                simulated_exit_code: Arc::new(AtomicI32::new(simulated_exit_code)),
                response_prefix: executor_id.to_string(),
            },
        })
    }

    /// Set the simulated exit code for this executor.
    #[allow(dead_code)]
    fn set_exit_code(&self, code: i32) {
        self.config.simulated_exit_code.store(code, Ordering::SeqCst);
    }

    /// Enroll with the access point and handle incoming tunnel requests.
    async fn enroll_and_handle_tunnels(
        &self,
        server_addr: SocketAddr,
        mock_service_port: u16,
    ) -> Result<()> {
        // Connect to access point
        let connection = self
            .endpoint
            .connect(server_addr, "test.fleet")?
            .await
            .context("connect to access point")?;

        // Open control stream and send Hello
        let (mut send, mut recv) = connection.open_bi().await?;

        let authz = AuthzContext::new(&self.config.tenant_id);
        let hello = Hello::new(&self.config.executor_id, authz)
            .with_label("os", "linux")
            .with_label("fleet", "test");

        send_control_message(&mut send, &ControlMessage::Hello(hello)).await?;

        // Read HelloAck
        let ack_bytes = read_control_message_bytes(&mut recv).await?;
        let ack_msg: ControlMessage = serde_json::from_slice(&ack_bytes)?;

        match ack_msg {
            ControlMessage::HelloAck(ack) => {
                if !ack.authorized {
                    anyhow::bail!("enrollment rejected: {:?}", ack.message);
                }
            }
            other => anyhow::bail!(
                "expected HelloAck, got {:?}",
                std::mem::discriminant(&other)
            ),
        }

        // Handle incoming tunnel requests
        loop {
            match connection.accept_bi().await {
                Ok((tunnel_send, tunnel_recv)) => {
                    let mock_port = mock_service_port;
                    let exit_code = self.config.simulated_exit_code.clone();
                    let prefix = self.config.response_prefix.clone();
                    tokio::spawn(async move {
                        if let Err(err) = handle_test_tunnel_with_exec(
                            tunnel_send,
                            tunnel_recv,
                            mock_port,
                            exit_code,
                            prefix,
                        )
                        .await
                        {
                            eprintln!("Tunnel handling error: {}", err);
                        }
                    });
                }
                Err(err) => {
                    if connection.close_reason().is_some() {
                        break;
                    }
                    eprintln!("Accept error: {}", err);
                    break;
                }
            }
        }

        Ok(())
    }
}

/// Handle an incoming tunnel request on the executor side with command execution.
async fn handle_test_tunnel_with_exec(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    mock_service_port: u16,
    simulated_exit_code: Arc<AtomicI32>,
    response_prefix: String,
) -> Result<()> {
    // Read OpenTunnel message
    let msg_bytes = read_tunnel_response_bytes(&mut recv).await?;
    let msg: ControlMessage = serde_json::from_slice(&msg_bytes)?;

    let _open_tunnel = match msg {
        ControlMessage::OpenTunnel(t) => t,
        other => {
            let error = ah_connectivity::control_messages::TunnelError::new(format!(
                "expected OpenTunnel, got {:?}",
                std::mem::discriminant(&other)
            ));
            send_control_message(&mut send, &ControlMessage::TunnelError(error)).await?;
            anyhow::bail!("unexpected message");
        }
    };

    // Connect to the mock command execution service
    let target_addr = format!("127.0.0.1:{}", mock_service_port);
    let mut tcp_stream = match TcpStream::connect(&target_addr).await {
        Ok(stream) => stream,
        Err(err) => {
            let error =
                ah_connectivity::control_messages::TunnelError::connection_refused(&target_addr);
            send_control_message(&mut send, &ControlMessage::TunnelError(error)).await?;
            anyhow::bail!("failed to connect to mock service: {}", err);
        }
    };

    // Send TunnelReady
    let ready = ah_connectivity::control_messages::TunnelReady::new(&target_addr);
    send_control_message(&mut send, &ControlMessage::TunnelReady(ready)).await?;

    // Custom command execution bridge - reads command, returns result
    // This simulates the command execution protocol
    let exit_code = simulated_exit_code.load(Ordering::SeqCst);

    // Read command from QUIC stream
    let mut command_buf = Vec::new();
    let mut chunk = [0u8; 4096];
    match timeout(Duration::from_secs(5), recv.read(&mut chunk)).await {
        Ok(Ok(Some(n))) if n > 0 => {
            command_buf.extend_from_slice(&chunk[..n]);
        }
        _ => {}
    }

    let command = String::from_utf8_lossy(&command_buf).to_string();

    // Generate response based on simulated behavior
    let response = if exit_code == 0 {
        format!("{}:OK:{}\n", response_prefix, command.trim())
    } else {
        format!("{}:FAILED:exit_code={}\n", response_prefix, exit_code)
    };

    // Write exit code and response
    let exit_line = format!("EXIT_CODE:{}\n", exit_code);
    send.write_all(exit_line.as_bytes()).await?;
    send.write_all(response.as_bytes()).await?;
    send.flush().await?;
    let _ = send.finish();

    // Forward to mock service for record keeping
    tcp_stream
        .write_all(format!("EXEC:{}:{}\n", response_prefix, command.trim()).as_bytes())
        .await?;
    tcp_stream.flush().await?;

    Ok(())
}

/// Bridge QUIC tunnel and local TCP connection on the executor side.
#[allow(dead_code)]
async fn bridge_executor_tunnel(
    mut quic_recv: quinn::RecvStream,
    mut quic_send: quinn::SendStream,
    tcp_read: tokio::net::tcp::OwnedReadHalf,
    mut tcp_write: tokio::net::tcp::OwnedWriteHalf,
) -> Result<()> {
    let mut tcp_read = tokio::io::BufReader::new(tcp_read);

    let quic_to_tcp = async {
        let mut buf = [0u8; 4096];
        loop {
            match quic_recv.read(&mut buf).await {
                Ok(Some(n)) if n > 0 => {
                    tcp_write.write_all(&buf[..n]).await?;
                    tcp_write.flush().await?;
                }
                _ => {
                    let _ = tcp_write.shutdown().await;
                    break;
                }
            }
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let tcp_to_quic = async {
        let mut buf = [0u8; 4096];
        loop {
            let n = tcp_read.read(&mut buf).await?;
            if n == 0 {
                let _ = quic_send.finish();
                break;
            }
            quic_send.write_all(&buf[..n]).await?;
            quic_send.flush().await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = tokio::join!(quic_to_tcp, tcp_to_quic);
    Ok(())
}

// =============================================================================
// Mock Command Execution Service
// =============================================================================

/// A mock service that receives and records command executions.
///
/// This simulates a local command execution endpoint that the tunnel connects to.
/// It records all received commands for verification.
struct MockCommandService {
    listener: TcpListener,
    local_addr: SocketAddr,
    /// Record of all commands received (executor_id -> commands)
    received_commands: Arc<RwLock<Vec<String>>>,
}

impl MockCommandService {
    async fn new() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = listener.local_addr()?;

        Ok(Self {
            listener,
            local_addr,
            received_commands: Arc::new(RwLock::new(Vec::new())),
        })
    }

    fn port(&self) -> u16 {
        self.local_addr.port()
    }

    fn received_commands(&self) -> Arc<RwLock<Vec<String>>> {
        self.received_commands.clone()
    }

    async fn run(self, mut shutdown: oneshot::Receiver<()>) -> Result<()> {
        loop {
            tokio::select! {
                Ok((stream, _)) = self.listener.accept() => {
                    let commands = self.received_commands.clone();
                    tokio::spawn(async move {
                        if let Err(err) = handle_mock_command(stream, commands).await {
                            eprintln!("Mock command handler error: {}", err);
                        }
                    });
                }
                _ = &mut shutdown => {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// Handle a mock command execution.
async fn handle_mock_command(
    mut stream: TcpStream,
    commands: Arc<RwLock<Vec<String>>>,
) -> Result<()> {
    let (reader, mut writer) = stream.split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    while reader.read_line(&mut line).await? > 0 {
        // Record the command
        {
            let mut cmds = commands.write().await;
            cmds.push(line.trim().to_string());
        }
        // Echo acknowledgment
        writer.write_all(b"ACK\n").await?;
        writer.flush().await?;
        line.clear();
    }

    Ok(())
}

// =============================================================================
// Helper Functions
// =============================================================================

/// Read a control message as raw bytes from a QUIC stream.
async fn read_control_message_bytes(recv: &mut quinn::RecvStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(n)) if n > 0 => {
                buf.extend_from_slice(&chunk[..n]);
                if serde_json::from_slice::<ControlMessage>(&buf).is_ok() {
                    return Ok(buf);
                }
                if buf.len() > 1024 * 1024 {
                    anyhow::bail!("message too large");
                }
            }
            Ok(_) => {
                if buf.is_empty() {
                    anyhow::bail!("empty message");
                }
                return Ok(buf);
            }
            Err(err) => {
                anyhow::bail!("read error: {}", err);
            }
        }
    }
}

/// Read a tunnel response message from a QUIC stream.
async fn read_tunnel_response_bytes(recv: &mut quinn::RecvStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(n)) if n > 0 => {
                buf.extend_from_slice(&chunk[..n]);
                if serde_json::from_slice::<ControlMessage>(&buf).is_ok() {
                    return Ok(buf);
                }
                if buf.len() > 64 * 1024 {
                    anyhow::bail!("response too large");
                }
            }
            Ok(_) => {
                if buf.is_empty() {
                    anyhow::bail!("empty response");
                }
                return Ok(buf);
            }
            Err(err) => {
                anyhow::bail!("read error: {}", err);
            }
        }
    }
}

/// Send a control message over a QUIC stream.
async fn send_control_message(send: &mut quinn::SendStream, msg: &ControlMessage) -> Result<()> {
    let json = serde_json::to_vec(msg)?;
    send.write_all(&json).await?;
    send.flush().await?;
    Ok(())
}

// =============================================================================
// Command Dispatch and Result Aggregation
// =============================================================================

/// Result of executing a command on a single executor.
#[derive(Debug, Clone)]
struct ExecutorResult {
    executor_id: String,
    exit_code: i32,
    stdout: String,
}

/// Aggregated result from running a command on multiple executors.
#[derive(Debug)]
struct AggregatedResult {
    results: Vec<ExecutorResult>,
    aggregate_exit_code: i32,
}

impl AggregatedResult {
    fn new(results: Vec<ExecutorResult>) -> Self {
        // Aggregate exit code: 0 if all succeeded, 1 if any failed
        let aggregate_exit_code = if results.iter().any(|r| r.exit_code != 0) {
            1
        } else {
            0
        };

        Self {
            results,
            aggregate_exit_code,
        }
    }

    fn succeeded(&self) -> bool {
        self.aggregate_exit_code == 0
    }

    fn partial_failure(&self) -> bool {
        let successes = self.results.iter().filter(|r| r.exit_code == 0).count();
        let failures = self.results.iter().filter(|r| r.exit_code != 0).count();
        successes > 0 && failures > 0
    }
}

/// Dispatch a command to all executors via HTTP CONNECT tunnels.
async fn dispatch_command_to_executors(
    connect_addr: SocketAddr,
    executor_ids: &[String],
    command: &str,
) -> Result<AggregatedResult> {
    let mut results = Vec::new();

    for executor_id in executor_ids {
        let result = execute_on_executor(connect_addr, executor_id, command).await?;
        results.push(result);
    }

    Ok(AggregatedResult::new(results))
}

/// Execute a command on a single executor via HTTP CONNECT tunnel.
async fn execute_on_executor(
    connect_addr: SocketAddr,
    executor_id: &str,
    command: &str,
) -> Result<ExecutorResult> {
    // Connect to HTTP CONNECT service
    let mut stream = TcpStream::connect(connect_addr)
        .await
        .context("connect to HTTP CONNECT service")?;

    // Send CONNECT request
    let connect_request = format!(
        "CONNECT {}:22 HTTP/1.1\r\n\
         Host: {}:22\r\n\
         \r\n",
        executor_id, executor_id
    );
    stream.write_all(connect_request.as_bytes()).await?;
    stream.flush().await?;

    // Read response
    let mut response_buf = [0u8; 256];
    let n = stream.read(&mut response_buf).await?;
    let response = String::from_utf8_lossy(&response_buf[..n]);

    if !response.contains("200") {
        anyhow::bail!("CONNECT failed: {}", response);
    }

    // Send command
    stream.write_all(command.as_bytes()).await?;
    stream.flush().await?;

    // Read response with timeout
    let mut result_buf = Vec::new();
    let mut chunk = [0u8; 4096];

    // Allow some time for the response (timeout is acceptable - we may have partial data)
    let _ = timeout(Duration::from_secs(5), async {
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    result_buf.extend_from_slice(&chunk[..n]);
                    // Check if we have a complete response (ends with newline)
                    if result_buf.ends_with(b"\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    })
    .await;

    let response_text = String::from_utf8_lossy(&result_buf).to_string();

    // Parse exit code from response
    let exit_code = if response_text.contains("EXIT_CODE:") {
        response_text
            .lines()
            .find(|l| l.starts_with("EXIT_CODE:"))
            .and_then(|l| l.strip_prefix("EXIT_CODE:"))
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(-1)
    } else {
        -1
    };

    Ok(ExecutorResult {
        executor_id: executor_id.to_string(),
        exit_code,
        stdout: response_text,
    })
}

// =============================================================================
// E2E Tests
// =============================================================================

/// Test command dispatch to multiple executors with result aggregation.
///
/// This test validates M4.5: Run-Everywhere with Real Sync + Exec
/// - Dispatch commands to multiple followers via SSH-over-CONNECT
/// - Collect and aggregate results from all executors
/// - Verify all executors received and executed the command
#[tokio::test]
async fn test_followers_run_dispatch_and_aggregate() {
    // Start mock command service (shared by all executors)
    let mock_service = MockCommandService::new().await.expect("create mock service");
    let mock_port = mock_service.port();
    let received_commands = mock_service.received_commands();

    let (mock_shutdown_tx, mock_shutdown_rx) = oneshot::channel();
    let mock_handle = tokio::spawn(async move { mock_service.run(mock_shutdown_rx).await });

    // Start access point
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let ap_addr = access_point.listen_addr();
    let registry = access_point.registry();
    let server_cert = access_point.server_cert();

    let (ap_shutdown_tx, ap_shutdown_rx) = oneshot::channel();
    let ap_handle = tokio::spawn(async move { access_point.run(ap_shutdown_rx).await });

    // Start HTTP CONNECT service
    let connect_service = TestHttpConnectService::new(registry.clone())
        .await
        .expect("create connect service");
    let connect_addr = connect_service.listen_addr();

    let (connect_shutdown_tx, connect_shutdown_rx) = oneshot::channel();
    let connect_handle =
        tokio::spawn(async move { connect_service.run(connect_shutdown_rx).await });

    // Give services time to start
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Create and enroll 3 executors
    let executor_ids = vec![
        "executor-alpha".to_string(),
        "executor-beta".to_string(),
        "executor-gamma".to_string(),
    ];

    let mut executor_handles = Vec::new();
    for executor_id in &executor_ids {
        let executor = TestExecutor::new(executor_id, TEST_TENANT_ID, server_cert.clone(), 0)
            .expect("create executor");

        let handle =
            tokio::spawn(
                async move { executor.enroll_and_handle_tunnels(ap_addr, mock_port).await },
            );
        executor_handles.push(handle);
    }

    // Wait for all executors to enroll (load-tolerant poll, not a fixed sleep).
    let enrolled = registry.wait_for_enrollment(3, TEST_TIMEOUT).await;

    // Verify all executors are enrolled
    assert_eq!(enrolled, 3, "all executors should be enrolled");

    // Dispatch command to all executors
    let command = "echo hello world";
    let result = timeout(
        TEST_TIMEOUT,
        dispatch_command_to_executors(connect_addr, &executor_ids, command),
    )
    .await
    .expect("dispatch should complete within timeout")
    .expect("dispatch should succeed");

    // Verify results
    assert_eq!(
        result.results.len(),
        3,
        "should have results from all executors"
    );
    assert!(result.succeeded(), "all commands should succeed");
    assert_eq!(
        result.aggregate_exit_code, 0,
        "aggregate exit code should be 0"
    );

    // Verify each executor received the command
    for executor_id in &executor_ids {
        let executor_result = result
            .results
            .iter()
            .find(|r| r.executor_id == *executor_id)
            .expect("should have result for executor");

        assert_eq!(
            executor_result.exit_code, 0,
            "executor {} should succeed",
            executor_id
        );
        assert!(
            executor_result.stdout.contains(executor_id),
            "response should identify executor"
        );
    }

    // Verify commands were recorded by mock service
    let commands = received_commands.read().await;
    assert!(
        commands.len() >= 3,
        "mock service should have received commands from all executors"
    );

    // Cleanup
    for handle in executor_handles {
        handle.abort();
    }
    let _ = connect_shutdown_tx.send(());
    let _ = ap_shutdown_tx.send(());
    let _ = mock_shutdown_tx.send(());
    let _ = connect_handle.await;
    let _ = ap_handle.await;
    let _ = mock_handle.await;
}

/// Test partial failure: one executor fails, others succeed.
///
/// This test validates M4.5 verification criteria:
/// - Partial failure: one container/executor fails -> aggregate non-zero
/// - Other results preserved despite the failure
#[tokio::test]
async fn test_partial_failure_aggregate_nonzero() {
    // Start mock command service
    let mock_service = MockCommandService::new().await.expect("create mock service");
    let mock_port = mock_service.port();

    let (mock_shutdown_tx, mock_shutdown_rx) = oneshot::channel();
    let mock_handle = tokio::spawn(async move { mock_service.run(mock_shutdown_rx).await });

    // Start access point
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let ap_addr = access_point.listen_addr();
    let registry = access_point.registry();
    let server_cert = access_point.server_cert();

    let (ap_shutdown_tx, ap_shutdown_rx) = oneshot::channel();
    let ap_handle = tokio::spawn(async move { access_point.run(ap_shutdown_rx).await });

    // Start HTTP CONNECT service
    let connect_service = TestHttpConnectService::new(registry.clone())
        .await
        .expect("create connect service");
    let connect_addr = connect_service.listen_addr();

    let (connect_shutdown_tx, connect_shutdown_rx) = oneshot::channel();
    let connect_handle =
        tokio::spawn(async move { connect_service.run(connect_shutdown_rx).await });

    // Give services time to start
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Create executors: 2 will succeed, 1 will fail
    let successful_ids = vec!["exec-success-1".to_string(), "exec-success-2".to_string()];
    let failing_id = "exec-failure".to_string();
    let all_ids: Vec<String> = successful_ids
        .iter()
        .cloned()
        .chain(std::iter::once(failing_id.clone()))
        .collect();

    let mut executor_handles = Vec::new();

    // Create successful executors (exit code 0)
    for executor_id in &successful_ids {
        let executor = TestExecutor::new(executor_id, TEST_TENANT_ID, server_cert.clone(), 0)
            .expect("create executor");

        let handle =
            tokio::spawn(
                async move { executor.enroll_and_handle_tunnels(ap_addr, mock_port).await },
            );
        executor_handles.push(handle);
    }

    // Create failing executor (exit code 1)
    let failing_executor = TestExecutor::new(&failing_id, TEST_TENANT_ID, server_cert.clone(), 1)
        .expect("create failing executor");

    let failing_handle = tokio::spawn(async move {
        failing_executor.enroll_and_handle_tunnels(ap_addr, mock_port).await
    });
    executor_handles.push(failing_handle);

    // Wait for all executors to enroll (load-tolerant poll, not a fixed sleep).
    let enrolled = registry.wait_for_enrollment(3, TEST_TIMEOUT).await;

    // Verify all executors are enrolled
    assert_eq!(enrolled, 3, "all executors should be enrolled");

    // Dispatch command to all executors
    let command = "run-tests";
    let result = timeout(
        TEST_TIMEOUT,
        dispatch_command_to_executors(connect_addr, &all_ids, command),
    )
    .await
    .expect("dispatch should complete within timeout")
    .expect("dispatch should succeed");

    // Verify partial failure semantics
    assert_eq!(
        result.results.len(),
        3,
        "should have results from all executors"
    );
    assert!(
        result.partial_failure(),
        "should detect partial failure scenario"
    );
    assert_eq!(
        result.aggregate_exit_code, 1,
        "aggregate exit code should be non-zero due to failure"
    );

    // Verify successful executors still have their results
    for executor_id in &successful_ids {
        let executor_result = result
            .results
            .iter()
            .find(|r| r.executor_id == *executor_id)
            .expect("should have result for successful executor");

        assert_eq!(
            executor_result.exit_code, 0,
            "executor {} should succeed",
            executor_id
        );
    }

    // Verify failing executor has non-zero exit code
    let failing_result = result
        .results
        .iter()
        .find(|r| r.executor_id == failing_id)
        .expect("should have result for failing executor");

    assert_ne!(
        failing_result.exit_code, 0,
        "failing executor should have non-zero exit code"
    );

    // Cleanup
    for handle in executor_handles {
        handle.abort();
    }
    let _ = connect_shutdown_tx.send(());
    let _ = ap_shutdown_tx.send(());
    let _ = mock_shutdown_tx.send(());
    let _ = connect_handle.await;
    let _ = ap_handle.await;
    let _ = mock_handle.await;
}

/// Test that executor not found returns appropriate error.
#[tokio::test]
async fn test_executor_not_found_error() {
    // Start access point
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let registry = access_point.registry();

    let (ap_shutdown_tx, ap_shutdown_rx) = oneshot::channel();
    let ap_handle = tokio::spawn(async move { access_point.run(ap_shutdown_rx).await });

    // Start HTTP CONNECT service (no executors enrolled)
    let connect_service = TestHttpConnectService::new(registry.clone())
        .await
        .expect("create connect service");
    let connect_addr = connect_service.listen_addr();

    let (connect_shutdown_tx, connect_shutdown_rx) = oneshot::channel();
    let connect_handle =
        tokio::spawn(async move { connect_service.run(connect_shutdown_rx).await });

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Try to dispatch to non-existent executor
    let result = execute_on_executor(connect_addr, "nonexistent-executor", "echo test").await;

    // Should fail with appropriate error
    assert!(result.is_err(), "should fail when executor not found");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("CONNECT failed") || err.contains("502"),
        "error should indicate CONNECT failure: {}",
        err
    );

    // Cleanup
    let _ = connect_shutdown_tx.send(());
    let _ = ap_shutdown_tx.send(());
    let _ = connect_handle.await;
    let _ = ap_handle.await;
}

/// Test concurrent command dispatch to multiple executors.
///
/// This verifies that the system handles concurrent tunnel requests correctly
/// without race conditions or lost messages.
#[tokio::test]
async fn test_concurrent_dispatch_no_race_conditions() {
    // Start mock command service
    let mock_service = MockCommandService::new().await.expect("create mock service");
    let mock_port = mock_service.port();
    let received_commands = mock_service.received_commands();

    let (mock_shutdown_tx, mock_shutdown_rx) = oneshot::channel();
    let mock_handle = tokio::spawn(async move { mock_service.run(mock_shutdown_rx).await });

    // Start access point
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let ap_addr = access_point.listen_addr();
    let registry = access_point.registry();
    let server_cert = access_point.server_cert();

    let (ap_shutdown_tx, ap_shutdown_rx) = oneshot::channel();
    let ap_handle = tokio::spawn(async move { access_point.run(ap_shutdown_rx).await });

    // Start HTTP CONNECT service
    let connect_service = TestHttpConnectService::new(registry.clone())
        .await
        .expect("create connect service");
    let connect_addr = connect_service.listen_addr();

    let (connect_shutdown_tx, connect_shutdown_rx) = oneshot::channel();
    let connect_handle =
        tokio::spawn(async move { connect_service.run(connect_shutdown_rx).await });

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Create 2 executors
    let executor_ids = vec![
        "concurrent-exec-1".to_string(),
        "concurrent-exec-2".to_string(),
    ];

    let mut executor_handles = Vec::new();
    for executor_id in &executor_ids {
        let executor = TestExecutor::new(executor_id, TEST_TENANT_ID, server_cert.clone(), 0)
            .expect("create executor");

        let handle =
            tokio::spawn(
                async move { executor.enroll_and_handle_tunnels(ap_addr, mock_port).await },
            );
        executor_handles.push(handle);
    }

    // Wait for enrollment (load-tolerant poll, not a fixed sleep).
    let enrolled = registry.wait_for_enrollment(2, TEST_TIMEOUT).await;
    assert_eq!(enrolled, 2, "all executors should be enrolled");

    // Dispatch multiple commands concurrently
    let commands = vec!["cmd-1", "cmd-2", "cmd-3"];
    let mut dispatch_handles = Vec::new();

    for cmd in &commands {
        let executor_ids = executor_ids.clone();
        let cmd = cmd.to_string();

        let handle = tokio::spawn(async move {
            dispatch_command_to_executors(connect_addr, &executor_ids, &cmd).await
        });
        dispatch_handles.push(handle);
    }

    // Wait for all dispatches to complete
    let mut all_results = Vec::new();
    for handle in dispatch_handles {
        let result = handle.await.expect("dispatch task should not panic");
        let result = result.expect("dispatch should succeed");
        all_results.push(result);
    }

    // Verify all dispatches succeeded
    assert_eq!(
        all_results.len(),
        commands.len(),
        "should have results from all concurrent dispatches"
    );

    for result in &all_results {
        assert!(
            result.succeeded(),
            "all concurrent dispatches should succeed"
        );
        assert_eq!(
            result.results.len(),
            executor_ids.len(),
            "each dispatch should reach all executors"
        );
    }

    // Verify mock service received all commands
    let cmds = received_commands.read().await;
    // Each command goes to each executor, so we expect 3 commands * 2 executors = 6 records
    assert!(
        cmds.len() >= commands.len() * executor_ids.len(),
        "mock service should have received all commands: got {}, expected >= {}",
        cmds.len(),
        commands.len() * executor_ids.len()
    );

    // Cleanup
    for handle in executor_handles {
        handle.abort();
    }
    let _ = connect_shutdown_tx.send(());
    let _ = ap_shutdown_tx.send(());
    let _ = mock_shutdown_tx.send(());
    let _ = connect_handle.await;
    let _ = ap_handle.await;
    let _ = mock_handle.await;
}
