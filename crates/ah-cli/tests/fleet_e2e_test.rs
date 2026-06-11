// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end test for fleet enrollment and HTTP CONNECT tunnel flow.
//!
//! This test validates the complete lifecycle of:

// Test code is allowed to use println!/eprintln! per Logging Guidelines
#![allow(clippy::disallowed_methods)]
//! 1. Access point starts with fleet QUIC listener and HTTP CONNECT listener
//! 2. Executor enrolls via QUIC protocol (Hello/HelloAck exchange)
//! 3. Executor appears in the registry with correct metadata
//! 4. HTTP CONNECT request opens a tunnel through the executor
//! 5. Tunnel establishment works end-to-end (TunnelReady received)
//!
//! # Test Architecture
//!
//! The test runs entirely in-process using async tasks:
//! - Access point QUIC service runs as a spawned task
//! - Access point HTTP CONNECT service runs as a spawned task
//! - Executor enrollment runs as a spawned task
//! - Mock local service (echo server) runs as a spawned task
//!
//! This approach allows the test to run in CI without external dependencies
//! and provides fine-grained control over timing and assertions.
//!
//! # Protocol Flow Tested
//!
//! ```text
//! Executor                    Access Point              HTTP Client
//!    |                             |                         |
//!    |--- QUIC Connect ----------->|                         |
//!    |--- Hello ------------------>|                         |
//!    |<-- HelloAck ----------------|                         |
//!    |                             |                         |
//!    |    [executor in registry]   |                         |
//!    |                             |                         |
//!    |                             |<-- HTTP CONNECT --------|
//!    |<-- OpenTunnel --------------|                         |
//!    |--- TunnelReady ------------>|                         |
//!    |                             |--- 200 Connection ----->|
//!    |<-- [bidirectional data] --->|<----------------------->|
//! ```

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
// Enrolled Executor Registry (simplified for testing)
// =============================================================================

/// Information about an enrolled executor in the test registry.
#[derive(Debug, Clone)]
struct TestEnrolledExecutor {
    executor_id: String,
    tenant_id: String,
    labels: HashMap<String, String>,
    connection: quinn::Connection,
}

/// Thread-safe registry for enrolled executors (test version).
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

    async fn contains(&self, executor_id: &str) -> bool {
        let executors = self.executors.read().await;
        executors.contains_key(executor_id)
    }

    async fn count(&self) -> usize {
        let executors = self.executors.read().await;
        executors.len()
    }
}

// =============================================================================
// TLS/QUIC Configuration Helpers
// =============================================================================

/// Generate a self-signed TLS certificate and server configuration for QUIC.
///
/// Returns (ServerConfig, CertificateDer) for server setup.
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
///
/// This is a simplified version of the access point fleet service that:
/// - Accepts QUIC connections from executors
/// - Validates Hello messages and responds with HelloAck
/// - Adds executors to the registry
/// - Supports opening tunnels to enrolled executors
struct TestAccessPoint {
    endpoint: Endpoint,
    registry: TestExecutorRegistry,
    local_addr: SocketAddr,
    expected_tenant_id: String,
    /// The server certificate (for clients to trust)
    server_cert: CertificateDer<'static>,
}

impl TestAccessPoint {
    /// Create a new test access point bound to an ephemeral port.
    ///
    /// Returns the access point along with its server certificate for clients.
    async fn new(expected_tenant_id: &str) -> Result<Self> {
        let (server_config, cert) = gen_test_server_config();

        // Bind to localhost with ephemeral port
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

    /// Get the server certificate for clients to trust.
    fn server_cert(&self) -> CertificateDer<'static> {
        self.server_cert.clone()
    }

    /// Get the address the access point is listening on.
    fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Get a reference to the executor registry.
    fn registry(&self) -> TestExecutorRegistry {
        self.registry.clone()
    }

    /// Run the access point, handling incoming connections.
    ///
    /// This method runs until the shutdown signal is received.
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
        // Finish the send stream to ensure message is delivered before closing
        let _ = send.finish();
        // Wait a moment to ensure message delivery before connection closes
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
    // In a real test, we'd handle heartbeats and tunnel requests here
    loop {
        match read_control_message_bytes(&mut recv).await {
            Ok(_) => {
                // Process message (heartbeat, goodbye, etc.)
                // For this test, we just acknowledge we received something
            }
            Err(_) => {
                // Connection closed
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
///
/// This service:
/// - Accepts TCP connections
/// - Parses HTTP CONNECT requests
/// - Looks up the target executor in the registry
/// - Opens a tunnel to the executor via QUIC
/// - Bridges the connections bidirectionally
struct TestHttpConnectService {
    listener: TcpListener,
    registry: TestExecutorRegistry,
    local_addr: SocketAddr,
}

impl TestHttpConnectService {
    /// Create a new HTTP CONNECT service bound to an ephemeral port.
    async fn new(registry: TestExecutorRegistry) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = listener.local_addr()?;

        Ok(Self {
            listener,
            registry,
            local_addr,
        })
    }

    /// Get the address the service is listening on.
    fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Run the HTTP CONNECT service until shutdown.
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
    let open_tunnel = OpenTunnel::new("127.0.0.1", port).with_reason("test");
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
// Test Executor (QUIC Client)
// =============================================================================

/// A minimal test executor that enrolls with an access point.
struct TestExecutor {
    endpoint: Endpoint,
    executor_id: String,
    tenant_id: String,
}

impl TestExecutor {
    /// Create a new test executor.
    fn new(
        executor_id: &str,
        tenant_id: &str,
        server_cert: CertificateDer<'static>,
    ) -> Result<Self> {
        let client_config = gen_test_client_config(server_cert);

        let client_addr: SocketAddr = "127.0.0.1:0".parse()?;
        let mut endpoint = Endpoint::client(client_addr)?;
        endpoint.set_default_client_config(client_config);

        Ok(Self {
            endpoint,
            executor_id: executor_id.to_string(),
            tenant_id: tenant_id.to_string(),
        })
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

        let authz = AuthzContext::new(&self.tenant_id);
        let hello = Hello::new(&self.executor_id, authz)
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

        // Handle incoming tunnel requests (spawned from HTTP CONNECT handler)
        loop {
            match connection.accept_bi().await {
                Ok((tunnel_send, tunnel_recv)) => {
                    let mock_port = mock_service_port;
                    tokio::spawn(async move {
                        if let Err(err) =
                            handle_test_tunnel(tunnel_send, tunnel_recv, mock_port).await
                        {
                            eprintln!("Tunnel handling error: {}", err);
                        }
                    });
                }
                Err(err) => {
                    // Connection closed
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

/// Handle an incoming tunnel request on the executor side.
async fn handle_test_tunnel(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    mock_service_port: u16,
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

    // Connect to the mock local service
    let target_addr = format!("127.0.0.1:{}", mock_service_port);
    let tcp_stream = match TcpStream::connect(&target_addr).await {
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

    // Bridge QUIC and TCP streams
    let (tcp_read, tcp_write) = tcp_stream.into_split();
    bridge_executor_tunnel(recv, send, tcp_read, tcp_write).await?;

    Ok(())
}

/// Bridge QUIC tunnel and local TCP connection on the executor side.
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
// Helper Functions
// =============================================================================

/// Read a control message as raw bytes from a QUIC stream.
async fn read_control_message_bytes(recv: &mut quinn::RecvStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    // For control messages, we read until we get a complete JSON object
    // or the stream closes (for Hello message, we expect a single JSON)
    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(n)) if n > 0 => {
                buf.extend_from_slice(&chunk[..n]);
                // Try to parse to see if we have a complete message
                if serde_json::from_slice::<ControlMessage>(&buf).is_ok() {
                    return Ok(buf);
                }
                if buf.len() > 1024 * 1024 {
                    anyhow::bail!("message too large");
                }
            }
            Ok(_) => {
                // Stream closed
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
// Mock Echo Service
// =============================================================================

/// Start a mock echo service on an ephemeral port.
///
/// The echo service reads lines and echoes them back with a prefix.
/// This simulates a local service (like SSH) that the tunnel connects to.
async fn start_mock_echo_service() -> Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

/// Handle a mock echo connection.
async fn handle_mock_echo(mut stream: TcpStream) -> Result<()> {
    let (reader, mut writer) = stream.split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    while reader.read_line(&mut line).await? > 0 {
        let response = format!("ECHO: {}", line);
        writer.write_all(response.as_bytes()).await?;
        writer.flush().await?;
        line.clear();
    }

    Ok(())
}

// =============================================================================
// E2E Tests
// =============================================================================

/// Test that an executor can enroll with the access point and appear in the registry.
///
/// This test validates steps 1-3 of the enrollment flow:
/// 1. Access point starts with fleet QUIC listener
/// 2. Executor connects and sends Hello message
/// 3. Access point validates and sends HelloAck
/// 4. Executor appears in the registry
#[tokio::test]
async fn test_executor_enrollment_and_registry() {
    // Start access point
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let ap_addr = access_point.listen_addr();
    let registry = access_point.registry();
    // Get the server certificate for the client to trust
    let server_cert = access_point.server_cert();

    let (ap_shutdown_tx, ap_shutdown_rx) = oneshot::channel();
    let ap_handle = tokio::spawn(async move { access_point.run(ap_shutdown_rx).await });

    // Give access point time to start
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Create executor with unique ID
    let executor_id = format!(
        "test-executor-{}",
        uuid::Uuid::new_v4().to_string().split('-').next().unwrap()
    );
    let executor =
        TestExecutor::new(&executor_id, TEST_TENANT_ID, server_cert).expect("create executor");

    // Enroll executor (run in background since it handles tunnel requests indefinitely)
    let executor_handle = tokio::spawn({
        let executor_id = executor_id.clone();
        async move {
            // We use a simple enrollment-only flow here, not the full tunnel handler
            let connection = executor
                .endpoint
                .connect(ap_addr, "test.fleet")
                .expect("initiate connection")
                .await
                .expect("complete connection");

            let (mut send, mut recv) = connection.open_bi().await.expect("open control stream");

            let authz = AuthzContext::new(TEST_TENANT_ID);
            let hello = Hello::new(&executor_id, authz)
                .with_label("os", "linux")
                .with_label("fleet", "test");

            send_control_message(&mut send, &ControlMessage::Hello(hello))
                .await
                .expect("send Hello");

            let ack_bytes = read_control_message_bytes(&mut recv).await.expect("read HelloAck");
            let ack_msg: ControlMessage =
                serde_json::from_slice(&ack_bytes).expect("parse HelloAck");

            match ack_msg {
                ControlMessage::HelloAck(ack) => {
                    assert!(ack.authorized, "executor should be authorized");
                    assert_eq!(ack.tenant_id, TEST_TENANT_ID);
                }
                other => panic!(
                    "expected HelloAck, got {:?}",
                    std::mem::discriminant(&other)
                ),
            }

            // Keep connection alive briefly
            tokio::time::sleep(Duration::from_millis(200)).await;
            drop(connection);
        }
    });

    // Wait for enrollment with timeout
    let result = timeout(TEST_TIMEOUT, executor_handle).await;
    assert!(result.is_ok(), "enrollment should complete within timeout");
    result.unwrap().expect("enrollment task should succeed");

    // Small delay to ensure registry is updated
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify executor is in registry
    assert!(
        registry.contains(&executor_id).await,
        "executor should be in registry"
    );
    assert_eq!(
        registry.count().await,
        1,
        "registry should have one executor"
    );

    // Verify executor metadata
    let enrolled = registry.get(&executor_id).await.expect("get executor from registry");
    assert_eq!(enrolled.executor_id, executor_id);
    assert_eq!(enrolled.tenant_id, TEST_TENANT_ID);
    assert_eq!(enrolled.labels.get("os"), Some(&"linux".to_string()));
    assert_eq!(enrolled.labels.get("fleet"), Some(&"test".to_string()));

    // Shutdown
    let _ = ap_shutdown_tx.send(());
    let _ = ap_handle.await;
}

/// Test the complete flow: enrollment, HTTP CONNECT, and tunnel establishment.
///
/// This test validates the full E2E flow:
/// 1. Access point starts with fleet QUIC and HTTP CONNECT listeners
/// 2. Executor enrolls successfully
/// 3. Client sends HTTP CONNECT request
/// 4. Tunnel is established through the executor
/// 5. Data flows end-to-end via the tunnel
#[tokio::test]
async fn test_enrollment_and_connect_flow() {
    // Start mock echo service
    let (echo_listener, echo_addr) = start_mock_echo_service().await.expect("start echo service");
    let echo_port = echo_addr.port();

    let echo_handle = tokio::spawn(async move {
        loop {
            if let Ok((stream, _)) = echo_listener.accept().await {
                tokio::spawn(async move {
                    let _ = handle_mock_echo(stream).await;
                });
            }
        }
    });

    // Start access point
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let ap_addr = access_point.listen_addr();
    let registry = access_point.registry();
    // Get the server certificate for the client to trust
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

    // Create and enroll executor
    let executor_id = format!(
        "test-executor-{}",
        uuid::Uuid::new_v4().to_string().split('-').next().unwrap()
    );
    let executor =
        TestExecutor::new(&executor_id, TEST_TENANT_ID, server_cert).expect("create executor");

    let executor_id_clone = executor_id.clone();
    let executor_handle =
        tokio::spawn(async move { executor.enroll_and_handle_tunnels(ap_addr, echo_port).await });

    // Enrollment (QUIC handshake + registration RPC) can take well over a fixed
    // 500 ms when the host is loaded. Poll until the executor appears in the
    // registry rather than assuming a fixed delay. The assertion strength is
    // unchanged — the executor MUST enroll — only the wait is made load-tolerant.
    let enroll_deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !registry.contains(&executor_id_clone).await {
        assert!(
            std::time::Instant::now() < enroll_deadline,
            "executor should be in registry after enrollment"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Open HTTP CONNECT tunnel
    let mut connect_stream =
        TcpStream::connect(connect_addr).await.expect("connect to HTTP CONNECT service");

    // Send CONNECT request targeting our executor
    let connect_request = format!(
        "CONNECT {}:{} HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         \r\n",
        executor_id_clone, echo_port, executor_id_clone, echo_port
    );
    connect_stream
        .write_all(connect_request.as_bytes())
        .await
        .expect("send CONNECT");
    connect_stream.flush().await.expect("flush CONNECT");

    // Read response
    let mut response_buf = [0u8; 256];
    let n = connect_stream.read(&mut response_buf).await.expect("read response");
    let response = String::from_utf8_lossy(&response_buf[..n]);

    assert!(
        response.contains("200"),
        "expected 200 response, got: {}",
        response
    );

    // Test bidirectional data flow through the tunnel
    let test_message = "Hello through tunnel!\n";
    connect_stream
        .write_all(test_message.as_bytes())
        .await
        .expect("write test message");
    connect_stream.flush().await.expect("flush test message");

    // Read echo response
    let mut echo_buf = [0u8; 256];
    let n = timeout(Duration::from_secs(5), connect_stream.read(&mut echo_buf))
        .await
        .expect("read timeout")
        .expect("read echo");
    let echo_response = String::from_utf8_lossy(&echo_buf[..n]);

    assert!(
        echo_response.contains("ECHO:"),
        "expected echo response, got: {}",
        echo_response
    );
    assert!(
        echo_response.contains("Hello through tunnel"),
        "echo should contain original message"
    );

    // Cleanup
    drop(connect_stream);
    let _ = connect_shutdown_tx.send(());
    let _ = ap_shutdown_tx.send(());
    echo_handle.abort();
    executor_handle.abort();
    let _ = connect_handle.await;
    let _ = ap_handle.await;
}

/// Test that enrollment is rejected for mismatched tenant IDs.
///
/// This validates the security property that executors cannot enroll
/// with a different tenant than expected.
#[tokio::test]
async fn test_enrollment_rejected_for_wrong_tenant() {
    // Start access point expecting TEST_TENANT_ID
    let access_point = TestAccessPoint::new(TEST_TENANT_ID).await.expect("create access point");
    let ap_addr = access_point.listen_addr();
    // Get the server certificate for the client to trust
    let server_cert = access_point.server_cert();

    let (ap_shutdown_tx, ap_shutdown_rx) = oneshot::channel();
    let ap_handle = tokio::spawn(async move { access_point.run(ap_shutdown_rx).await });

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Try to enroll with wrong tenant
    let wrong_tenant_id = "11111111-1111-1111-1111-111111111111";
    let executor_id = "wrong-tenant-executor";
    let executor =
        TestExecutor::new(executor_id, wrong_tenant_id, server_cert).expect("create executor");

    let result = timeout(Duration::from_secs(5), async {
        let connection = executor
            .endpoint
            .connect(ap_addr, "test.fleet")
            .expect("initiate connection")
            .await
            .expect("complete connection");

        let (mut send, mut recv) = connection.open_bi().await.expect("open control stream");

        let authz = AuthzContext::new(wrong_tenant_id);
        let hello = Hello::new(executor_id, authz);

        send_control_message(&mut send, &ControlMessage::Hello(hello))
            .await
            .expect("send Hello");

        // Try to read the response, handling both success and connection close scenarios
        match read_control_message_bytes(&mut recv).await {
            Ok(ack_bytes) => {
                let ack_msg: ControlMessage =
                    serde_json::from_slice(&ack_bytes).expect("parse response");
                Some(ack_msg)
            }
            Err(_) => {
                // Connection was closed before/after receiving nack - this is acceptable
                // The important thing is that enrollment was rejected
                None
            }
        }
    })
    .await;

    match result {
        Ok(Some(ControlMessage::HelloAck(ack))) => {
            assert!(
                !ack.authorized,
                "executor should NOT be authorized with wrong tenant"
            );
        }
        Ok(None) => {
            // Connection closed, which is also valid - enrollment was rejected
            // The server may close the connection after sending the nack
        }
        Ok(other) => panic!(
            "expected unauthorized HelloAck or connection close, got {:?}",
            other
        ),
        Err(_) => panic!("test timed out"),
    }

    let _ = ap_shutdown_tx.send(());
    let _ = ap_handle.await;
}

/// Test that HTTP CONNECT returns 502 when executor is not found.
#[tokio::test]
async fn test_http_connect_executor_not_found() {
    let registry = TestExecutorRegistry::new();

    let connect_service =
        TestHttpConnectService::new(registry).await.expect("create connect service");
    let connect_addr = connect_service.listen_addr();

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = tokio::spawn(async move { connect_service.run(shutdown_rx).await });

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Try to connect to non-existent executor
    let mut stream =
        TcpStream::connect(connect_addr).await.expect("connect to HTTP CONNECT service");

    let request = "CONNECT nonexistent-executor:22 HTTP/1.1\r\n\r\n";
    stream.write_all(request.as_bytes()).await.expect("send request");
    stream.flush().await.expect("flush");

    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf).await.expect("read response");
    let response = String::from_utf8_lossy(&buf[..n]);

    assert!(
        response.contains("502"),
        "expected 502 response, got: {}",
        response
    );
    assert!(
        response.contains("not found") || response.contains("Executor not found"),
        "response should mention executor not found"
    );

    let _ = shutdown_tx.send(());
    let _ = handle.await;
}
