// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Connectivity core: path selection and mock-capable state machine.
//! The implementation is intentionally lightweight for milestone M2:
//! it sequences transport methods (direct → connect → relay), records
//! RTTs from the SSH bridge, and emits structured path events that
//! downstream components (REST/TUI) can consume.
//!
//! # M5: Tenant Context in QUIC Control Connections
//!
//! This module implements tenant context propagation over QUIC control
//! connections for executor<->access point communication. All control
//! messages include an `AuthzContext` that binds the executor to a specific
//! tenant, preventing cross-tenant task assignment and data leakage.

pub mod control_messages;

use ah_domain_types::TransportMethod;
use ah_logging::CliLoggingArgs;
use ah_ssh_bridge::{SshBridge, SshError, SshErrorKind, SshTarget, TunnelIo};
use anyhow::Result;
use chrono::{DateTime, Utc};
use pin_project_lite::pin_project;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::runtime::{Handle, Runtime};
use tokio::task;
use tracing::{debug, info, warn};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::FromDer;

/// Path event kinds surfaced to observability consumers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PathEventKind {
    Fixed,
    Degraded,
    Restored,
}

/// Structured path event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct PathEvent {
    pub kind: PathEventKind,
    pub method: TransportMethod,
    pub rtt_ms: Option<u64>,
    pub relay: Option<String>,
    pub at: DateTime<Utc>,
    pub message: Option<String>,
}

/// Connectivity error kinds for consumers to branch on.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum ConnectivityErrorKind {
    #[error("timeout")]
    Timeout,
    #[error("unreachable")]
    Unreachable,
    #[error("unauthorized")]
    Unauthorized,
}

/// Error returned by the path selector.
#[derive(Debug, Error, Clone)]
#[error("{kind}: {message}")]
pub struct ConnectivityError {
    pub kind: ConnectivityErrorKind,
    pub method: Option<TransportMethod>,
    pub message: String,
    pub at: DateTime<Utc>,
}

impl ConnectivityError {
    fn from_ssh(method: TransportMethod, err: SshError) -> Self {
        let kind = match err.kind {
            SshErrorKind::Timeout => ConnectivityErrorKind::Timeout,
            SshErrorKind::Unauthorized => ConnectivityErrorKind::Unauthorized,
            _ => ConnectivityErrorKind::Unreachable,
        };
        Self {
            kind,
            method: Some(method),
            message: err.message,
            at: err.at,
        }
    }
}

/// Result of a successful fixation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathFixation {
    pub method: TransportMethod,
    pub rtt_ms: u64,
    pub relay: Option<String>,
}

/// Event sink trait so tests can collect events without real logging.
pub trait EventSink: Send + Sync {
    fn emit(&self, evt: PathEvent);
}

/// Thread-safe collector used in tests.
#[derive(Default, Clone)]
pub struct VecEventSink {
    pub events: Arc<Mutex<Vec<PathEvent>>>,
}

impl EventSink for VecEventSink {
    fn emit(&self, evt: PathEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(evt);
        }
    }
}

/// Connectivity manager holding state for one follower path.
pub struct PathSelector<B: SshBridge, S: EventSink> {
    bridge: B,
    sink: S,
    target: SshTarget,
    methods: Vec<TransportMethod>,
    active: Option<PathFixation>,
    timeout: Duration,
}

impl<B: SshBridge, S: EventSink> PathSelector<B, S> {
    pub fn new(
        bridge: B,
        sink: S,
        target: SshTarget,
        methods: Vec<TransportMethod>,
        timeout: Duration,
    ) -> Self {
        Self {
            bridge,
            sink,
            target,
            methods,
            active: None,
            timeout,
        }
    }

    /// Attempt to establish a path using the configured preference order.
    pub fn establish(&mut self) -> Result<PathFixation, ConnectivityError> {
        let mut last_err = None;
        for method in &self.methods {
            debug!(component = "ah-connectivity", ?method, "attempting path");
            match self.try_method(*method) {
                Ok(fix) => {
                    self.active = Some(fix.clone());
                    self.emit(
                        PathEventKind::Fixed,
                        fix.method,
                        Some(fix.rtt_ms),
                        fix.relay.clone(),
                        "path fixed",
                    );
                    return Ok(fix);
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| ConnectivityError {
            kind: ConnectivityErrorKind::Unreachable,
            method: None,
            message: "no methods available".to_string(),
            at: Utc::now(),
        }))
    }

    /// Mark path degraded and attempt re-route starting after the current method.
    pub fn degrade_and_reroute(&mut self) -> Result<PathFixation, ConnectivityError> {
        let current_method = self.active.as_ref().map(|f| f.method);
        if let Some(m) = current_method {
            let relay = self.active.as_ref().and_then(|f| f.relay.clone());
            self.emit(PathEventKind::Degraded, m, None, relay, "path degraded");
        }
        let start_idx = current_method
            .and_then(|m| self.methods.iter().position(|p| *p == m))
            .map(|i| (i + 1) % self.methods.len())
            .unwrap_or(0);

        let mut idx = start_idx;
        let mut attempts = 0;
        let mut last_err = None;
        while attempts < self.methods.len() {
            let method = self.methods[idx];
            match self.try_method(method) {
                Ok(fix) => {
                    self.active = Some(fix.clone());
                    let kind = PathEventKind::Restored;
                    self.emit(
                        kind,
                        fix.method,
                        Some(fix.rtt_ms),
                        fix.relay.clone(),
                        "path restored",
                    );
                    return Ok(fix);
                }
                Err(err) => last_err = Some(err),
            }
            attempts += 1;
            idx = (idx + 1) % self.methods.len();
        }

        Err(last_err.unwrap_or_else(|| ConnectivityError {
            kind: ConnectivityErrorKind::Unreachable,
            method: None,
            message: "no alternate path available".to_string(),
            at: Utc::now(),
        }))
    }

    fn emit(
        &self,
        kind: PathEventKind,
        method: TransportMethod,
        rtt_ms: Option<u64>,
        relay: Option<String>,
        message: impl Into<String>,
    ) {
        let evt = PathEvent {
            kind,
            method,
            rtt_ms,
            relay,
            at: Utc::now(),
            message: Some(message.into()),
        };
        self.sink.emit(evt);
    }

    fn try_method(&self, method: TransportMethod) -> Result<PathFixation, ConnectivityError> {
        let mut session = self
            .bridge
            .open(&self.target, method)
            .map_err(|e| ConnectivityError::from_ssh(method, e))?;
        let relay = session.relay_hint();

        // Perform probe to derive RTT.
        let rtt = session.probe().map_err(|e| ConnectivityError::from_ssh(method, e))?;

        if rtt > self.timeout {
            warn!(
                component = "ah-connectivity",
                ?method,
                rtt_ms = rtt.as_millis(),
                timeout_ms = self.timeout.as_millis(),
                "probe timed out"
            );
            return Err(ConnectivityError {
                kind: ConnectivityErrorKind::Timeout,
                method: Some(method),
                message: format!("probe exceeded timeout {:?}", self.timeout),
                at: Utc::now(),
            });
        }

        info!(
            component = "ah-connectivity",
            ?method,
            rtt_ms = rtt.as_millis(),
            "path fixed"
        );

        Ok(PathFixation {
            method,
            rtt_ms: rtt.as_millis() as u64,
            relay,
        })
    }
}

/// Convenience helper to initialize logging for integration tests.
pub fn init_test_logging(binary: &str) {
    let args = CliLoggingArgs::default();
    let _ = args.init_with_default_level(binary, false, ah_logging::CliLogLevel::Info);
}

/// Client identity used for mutual TLS.
#[derive(Debug)]
pub struct ClientIdentity {
    pub cert_chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

impl Clone for ClientIdentity {
    fn clone(&self) -> Self {
        Self {
            cert_chain: self.cert_chain.clone(),
            key: self.key.clone_key(),
        }
    }
}

/// TLS/identity configuration for QUIC clients.
#[derive(Debug, Clone)]
pub struct QuicClientParams {
    pub server_name: String,
    pub roots: RootCertStore,
    pub expected_spiffe_id: Option<String>,
    pub client_auth: Option<ClientIdentity>,
}

impl QuicClientParams {
    pub fn new(server_name: impl Into<String>, roots: RootCertStore) -> Self {
        Self {
            server_name: server_name.into(),
            roots,
            expected_spiffe_id: None,
            client_auth: None,
        }
    }

    pub fn with_expected_spiffe_id(mut self, spiffe: impl Into<String>) -> Self {
        self.expected_spiffe_id = Some(spiffe.into());
        self
    }

    pub fn with_client_identity(mut self, id: ClientIdentity) -> Self {
        self.client_auth = Some(id);
        self
    }
}

/// Install the preferred crypto provider (aws-lc when available, otherwise ring).
pub fn install_default_crypto_provider() {
    if rustls::crypto::aws_lc_rs::default_provider().install_default().is_err() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// Real QUIC-based bridge that satisfies the `SshBridge` trait using the `quinn`
/// stack (rustls-backed).
///
/// The bridge keeps a multi-threaded Tokio runtime internally so callers can
/// remain synchronous. It connects to per-transport endpoints and measures RTT
/// via a ping/pong exchange on a fresh QUIC bidirectional stream. The same
/// connection can be reused by higher layers for HTTP CONNECT relaying when
/// desired; the session exposes both probe semantics and tunnel creation.
pub struct RealQuicBridge {
    endpoints: Vec<(TransportMethod, SocketAddr)>,
    server_name_sni: String,
    connect_timeout: Duration,
    probe_payload: Vec<u8>,
    handle: Handle,
    endpoint: quinn::Endpoint,
    connections: Arc<Mutex<Vec<(TransportMethod, quinn::Connection)>>>,
    _owned_runtime: Option<Runtime>,
}

impl RealQuicBridge {
    /// Create a new bridge. `endpoints` must contain at least one transport
    /// address; typically direct/connect/relay map to different listeners.
    pub fn new(
        endpoints: Vec<(TransportMethod, SocketAddr)>,
        params: QuicClientParams,
        connect_timeout: Duration,
    ) -> Result<Self> {
        install_default_crypto_provider();
        let (handle, owned_runtime) = match Handle::try_current() {
            Ok(handle) => (handle, None),
            Err(_) => {
                let rt = Runtime::new()?;
                (rt.handle().clone(), Some(rt))
            }
        };

        let client_config = build_client_config(&params)?;
        let client_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let mut endpoint = quinn::Endpoint::client(client_addr)?;
        endpoint.set_default_client_config(client_config.clone());

        Ok(Self {
            endpoints,
            server_name_sni: params.server_name.clone(),
            connect_timeout,
            probe_payload: b"ping".to_vec(),
            handle,
            endpoint,
            connections: Arc::new(Mutex::new(Vec::new())),
            _owned_runtime: owned_runtime,
        })
    }

    fn connection_for_method(
        &self,
        method: TransportMethod,
    ) -> Result<quinn::Connection, SshError> {
        let mut guard = self
            .connections
            .lock()
            .map_err(|_| SshError::new(SshErrorKind::Disconnected, "connection cache poisoned"))?;
        if let Some((_, conn)) = guard.iter().find(|(m, _)| *m == method) {
            if conn.close_reason().is_none() {
                return Ok(conn.clone());
            }
        }

        let addr = self
            .endpoints
            .iter()
            .find(|(m, _)| *m == method)
            .map(|(_, addr)| *addr)
            .ok_or_else(|| {
                SshError::new(SshErrorKind::Unreachable, "unknown transport endpoint")
            })?;
        let handle = self.handle.clone();
        let server_name = self.server_name_sni.clone();
        let timeout = self.connect_timeout;
        let connecting = self
            .endpoint
            .connect(addr, &server_name)
            .map_err(|e| SshError::new(SshErrorKind::Unreachable, format!("connect: {e}")))?;

        let conn = task::block_in_place(|| {
            handle.block_on(async {
                tokio::time::timeout(timeout, connecting)
                    .await
                    .map_err(|_| SshError::new(SshErrorKind::Timeout, "quic handshake timed out"))?
                    .map_err(|e| {
                        let msg = e.to_string();
                        let lower = msg.to_lowercase();
                        let kind = if lower.contains("certificate") || lower.contains("handshake") {
                            SshErrorKind::Unauthorized
                        } else {
                            SshErrorKind::Unreachable
                        };
                        SshError::new(kind, format!("handshake: {msg}"))
                    })
            })
        })?;
        if let Some(slot) = guard.iter_mut().find(|(m, _)| *m == method) {
            *slot = (method, conn.clone());
        } else {
            guard.push((method, conn.clone()));
        }
        Ok(conn)
    }

    /// Open an HTTP CONNECT tunnel over QUIC for the requested authority.
    pub fn open_connect(
        &self,
        method: TransportMethod,
        authority: &str,
    ) -> Result<QuicDuplexStream, SshError> {
        let conn = self.connection_for_method(method)?;
        let timeout = self.connect_timeout;
        let authority = authority.to_string();
        let fut = perform_http_connect(conn, authority.clone());
        task::block_in_place(|| {
            self.handle
                .block_on(tokio::time::timeout(timeout, fut))
                .map_err(|_| SshError::new(SshErrorKind::Timeout, "CONNECT handshake timed out"))?
        })
    }

    /// Relay bytes between a CONNECT tunnel and a TCP socket with backpressure awareness.
    pub fn relay_tcp(
        &self,
        method: TransportMethod,
        authority: &str,
        tcp_addr: SocketAddr,
    ) -> Result<(u64, u64), SshError> {
        let mut tunnel = self.open_connect(method, authority)?;
        let fut = async move {
            let mut tcp = tokio::net::TcpStream::connect(tcp_addr).await.map_err(|e| {
                SshError::new(SshErrorKind::Unreachable, format!("tcp connect: {e}"))
            })?;
            tokio::io::copy_bidirectional(&mut tunnel, &mut tcp)
                .await
                .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("relay: {e}")))
        };
        task::block_in_place(|| self.handle.block_on(fut))
    }

    /// Get the underlying QUIC connection for a transport method.
    ///
    /// This allows the caller to perform advanced operations on the connection,
    /// such as accepting incoming bidirectional streams for tunnel handling.
    ///
    /// # Arguments
    ///
    /// * `method` - The transport method to get the connection for
    ///
    /// # Returns
    ///
    /// The QUIC connection if one exists for the given method, or an error if
    /// the connection is not established or has been closed.
    pub fn get_connection(&self, method: TransportMethod) -> Result<quinn::Connection, SshError> {
        self.connection_for_method(method)
    }

    /// Get the tokio runtime handle used by this bridge.
    ///
    /// This is useful for spawning tasks that need to run in the same runtime
    /// as the bridge, especially when accepting incoming QUIC streams.
    pub fn runtime_handle(&self) -> Handle {
        self.handle.clone()
    }
}

impl Drop for RealQuicBridge {
    fn drop(&mut self) {
        self.endpoint.close(0u32.into(), b"bridge-drop");
    }
}

impl SshBridge for RealQuicBridge {
    fn open(
        &self,
        target: &SshTarget,
        method: TransportMethod,
    ) -> Result<Box<dyn ah_ssh_bridge::SshSession>, SshError> {
        let conn = self.connection_for_method(method)?;
        let relay = self
            .endpoints
            .iter()
            .find(|(m, _)| *m == method)
            .map(|(_, addr)| addr.to_string());
        Ok(Box::new(QuicSession {
            connection: conn,
            runtime: self.handle.clone(),
            probe_payload: self.probe_payload.clone(),
            probe_timeout: self.connect_timeout,
            relay,
            tunnel_authority: format!("{}:{}", target.host, target.port),
            tenant_id: None, // TODO: Extract from connection metadata or parameters
        }))
    }
}

/// QUIC session wrapping a `quinn::Connection` and implementing probe-based RTT
/// measurement used by the path selector.
///
/// # M5: Tenant Context
///
/// Each session can optionally carry a tenant_id that will be validated on
/// every control message exchange. This ensures that executors can only
/// communicate with the access point for their assigned tenant.
pub struct QuicSession {
    connection: quinn::Connection,
    runtime: Handle,
    probe_payload: Vec<u8>,
    probe_timeout: Duration,
    relay: Option<String>,
    tunnel_authority: String,
    /// Optional tenant_id for this session.
    ///
    /// When set, this is validated against control messages to prevent
    /// cross-tenant communication. See M5 milestone in Multi-Tenant-Access-Point.status.org
    pub tenant_id: Option<String>,
}

impl QuicSession {
    /// Set the tenant_id for this session.
    ///
    /// This should be called immediately after session creation with the
    /// tenant_id extracted from the enrollment token or SPIFFE certificate.
    ///
    /// # Security
    ///
    /// The tenant_id MUST come from a validated source. Once set, it cannot
    /// be changed for the lifetime of the session.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    /// Get the tenant_id for this session, if set.
    pub fn tenant_id(&self) -> Option<&str> {
        self.tenant_id.as_deref()
    }

    /// Validate that a control message matches this session's tenant.
    ///
    /// # Security
    ///
    /// This MUST be called on every received control message to prevent
    /// tenant spoofing. Returns an error if:
    /// - The session has no tenant_id set
    /// - The message's tenant_id doesn't match the session's tenant_id
    pub fn validate_control_message(
        &self,
        message: &control_messages::ControlMessage,
    ) -> Result<(), control_messages::TenantValidationError> {
        let session_tenant = self
            .tenant_id
            .as_ref()
            .ok_or(control_messages::TenantValidationError::Missing)?;

        message.validate_tenant(session_tenant)
    }

    /// Send a control message over a new QUIC stream.
    ///
    /// Opens a fresh bidirectional stream and sends the control message
    /// serialized as JSON. This is used for Hello, Heartbeat, and Goodbye
    /// messages.
    ///
    /// # Security
    ///
    /// Before calling this, ensure the message's tenant_id matches the
    /// session's tenant_id by calling validate_control_message.
    pub async fn send_control_message(
        &self,
        message: &control_messages::ControlMessage,
    ) -> Result<(), SshError> {
        let json = serde_json::to_vec(message)
            .map_err(|e| SshError::new(SshErrorKind::Protocol, format!("serialize: {e}")))?;

        let (mut send, _recv) = self
            .connection
            .open_bi()
            .await
            .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("open_bi: {e}")))?;

        send.write_all(&json)
            .await
            .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("send: {e}")))?;

        send.finish()
            .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("finish: {e}")))?;

        Ok(())
    }

    /// Receive a control message from a QUIC stream.
    ///
    /// Reads JSON from the provided stream and deserializes it as a control
    /// message. The caller is responsible for validating the message's
    /// tenant_id using validate_control_message.
    pub async fn receive_control_message(
        recv: &mut quinn::RecvStream,
    ) -> Result<control_messages::ControlMessage, SshError> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];

        loop {
            let n = recv
                .read(&mut chunk)
                .await
                .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("recv: {e}")))?;

            let n = n.ok_or_else(|| SshError::new(SshErrorKind::Protocol, "stream closed"))?;

            if n == 0 {
                break;
            }

            buf.extend_from_slice(&chunk[..n]);

            // Limit message size to prevent DoS
            if buf.len() > 1024 * 1024 {
                return Err(SshError::new(
                    SshErrorKind::Protocol,
                    "control message too large",
                ));
            }
        }

        serde_json::from_slice(&buf)
            .map_err(|e| SshError::new(SshErrorKind::Protocol, format!("deserialize: {e}")))
    }
}

impl ah_ssh_bridge::SshSession for QuicSession {
    fn rtt_estimate(&self) -> Option<Duration> {
        Some(Duration::from_millis(
            self.connection.rtt().as_millis() as u64
        ))
    }

    fn probe(&mut self) -> Result<Duration, SshError> {
        let payload = self.probe_payload.clone();
        let timeout = self.probe_timeout;
        let conn = self.connection.clone();
        let fut = async move {
            let start = tokio::time::Instant::now();
            let (mut send, mut recv) = conn
                .open_bi()
                .await
                .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("open_bi: {e}")))?;

            send.write_all(&payload)
                .await
                .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("send: {e}")))?;
            send.finish()
                .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("finish: {e}")))?;

            let mut buf = vec![0u8; payload.len()];
            recv.read_exact(&mut buf)
                .await
                .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("recv: {e}")))?;

            let elapsed = start.elapsed();
            Ok::<Duration, SshError>(elapsed)
        };

        task::block_in_place(|| {
            self.runtime
                .block_on(tokio::time::timeout(timeout, fut))
                .map_err(|_| SshError::new(SshErrorKind::Timeout, "probe timed out"))
        })?
    }

    fn relay_hint(&self) -> Option<String> {
        self.relay.clone()
    }

    fn open_tunnel(&mut self, _target: &SshTarget) -> Result<TunnelIo, SshError> {
        let conn = self.connection.clone();
        let authority = self.tunnel_authority.clone();
        let timeout = self.probe_timeout;
        let fut = perform_http_connect(conn, authority);
        let stream = task::block_in_place(|| {
            self.runtime
                .block_on(tokio::time::timeout(timeout, fut))
                .map_err(|_| SshError::new(SshErrorKind::Timeout, "CONNECT handshake timed out"))?
        })?;
        Ok(Box::new(stream))
    }
}

fn build_client_config(params: &QuicClientParams) -> Result<quinn::ClientConfig> {
    let verifier = Arc::new(SpiffeVerifier::new(
        params.roots.clone(),
        params.expected_spiffe_id.clone(),
    )?);
    let mut tls = match &params.client_auth {
        Some(id) => ClientConfig::builder()
            .with_root_certificates(params.roots.clone())
            .with_client_auth_cert(id.cert_chain.clone(), id.key.clone_key())?,
        None => ClientConfig::builder()
            .with_root_certificates(params.roots.clone())
            .with_no_client_auth(),
    };
    tls.dangerous().set_certificate_verifier(verifier);
    tls.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
    Ok(quinn::ClientConfig::new(Arc::new(client_crypto)))
}

#[derive(Debug)]
struct SpiffeVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    expected: Option<String>,
}

impl SpiffeVerifier {
    fn new(roots: RootCertStore, expected: Option<String>) -> anyhow::Result<Self> {
        let inner = WebPkiServerVerifier::builder(Arc::new(roots))
            .build()
            .map_err(|e| anyhow::anyhow!("verifier: {e}"))?;
        Ok(Self { inner, expected })
    }

    fn validate_spiffe(&self, end_entity: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let expected = match &self.expected {
            Some(v) => v,
            None => return Ok(()),
        };
        let (_, cert) = x509_parser::certificate::X509Certificate::from_der(end_entity.as_ref())
            .map_err(|_| rustls::Error::General("x509 parse failed".into()))?;
        let san = cert
            .subject_alternative_name()
            .map_err(|_| rustls::Error::General("san parse failed".into()))?
            .ok_or_else(|| rustls::Error::General("missing SAN".into()))?;
        let matched = san
            .value
            .general_names
            .iter()
            .any(|gn| matches!(gn, GeneralName::URI(uri) if uri == expected));
        if matched {
            Ok(())
        } else {
            Err(rustls::Error::General("SPIFFE ID mismatch".into()))
        }
    }
}

impl ServerCertVerifier for SpiffeVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        self.validate_spiffe(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pin_project! {
    /// Duplex QUIC stream that implements AsyncRead/AsyncWrite for CONNECT relays.
    pub struct QuicDuplexStream {
        #[pin]
        send: quinn::SendStream,
        #[pin]
        recv: quinn::RecvStream,
        buffer: Vec<u8>,
    }
}

impl QuicDuplexStream {
    pub fn new(send: quinn::SendStream, recv: quinn::RecvStream, buffer: Vec<u8>) -> Self {
        Self { send, recv, buffer }
    }
}

impl AsyncRead for QuicDuplexStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let this = self.project();
        if !this.buffer.is_empty() {
            let to_copy = std::cmp::min(buf.remaining(), this.buffer.len());
            buf.put_slice(&this.buffer[..to_copy]);
            this.buffer.drain(..to_copy);
            return std::task::Poll::Ready(Ok(()));
        }
        this.recv.poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicDuplexStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        let this = self.project();
        this.send.poll_write(cx, data).map_err(io::Error::other)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let this = self.project();
        this.send.poll_flush(cx).map_err(io::Error::other)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let mut this = self.project();
        match this.send.finish() {
            Ok(_) => std::task::Poll::Ready(Ok(())),
            Err(e) => std::task::Poll::Ready(Err(io::Error::other(e))),
        }
    }
}

async fn perform_http_connect(
    conn: quinn::Connection,
    authority: String,
) -> Result<QuicDuplexStream, SshError> {
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("open_bi: {e}")))?;
    let req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    send.write_all(req.as_bytes())
        .await
        .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("send: {e}")))?;
    send.flush()
        .await
        .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("flush: {e}")))?;

    let mut response = Vec::with_capacity(256);
    let mut scratch = [0u8; 256];
    loop {
        let n = recv
            .read(&mut scratch)
            .await
            .map_err(|e| SshError::new(SshErrorKind::Disconnected, format!("recv: {e}")))?;
        let n =
            n.ok_or_else(|| SshError::new(SshErrorKind::Protocol, "CONNECT response truncated"))?;
        if n == 0 {
            return Err(SshError::new(
                SshErrorKind::Protocol,
                "CONNECT response truncated",
            ));
        }
        response.extend_from_slice(&scratch[..n]);
        if let Some(pos) = response.windows(4).position(|w| w == b"\r\n\r\n") {
            let header_end = pos + 4;
            let remainder = response.split_off(header_end);
            let header = std::str::from_utf8(&response)
                .map_err(|_| SshError::new(SshErrorKind::Protocol, "CONNECT response not utf8"))?;
            if !header.starts_with("HTTP/1.1 200") && !header.starts_with("HTTP/1.0 200") {
                return Err(SshError::new(
                    SshErrorKind::Unauthorized,
                    format!("CONNECT failed: {header}"),
                ));
            }
            return Ok(QuicDuplexStream::new(send, recv, remainder));
        }
        if response.len() > 4096 {
            return Err(SshError::new(
                SshErrorKind::Protocol,
                "CONNECT response too large",
            ));
        }
    }
}
