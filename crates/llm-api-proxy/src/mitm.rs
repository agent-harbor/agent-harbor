// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Narrow raw TLS MITM listener for redirected HTTPS TCP connections.
//!
//! This module intentionally implements only the first production replacement
//! slice for mitmproxy: accept a local TCP connection redirected from an HTTPS
//! origin, terminate TLS with process-provided CA material, route HTTP/1.1 or
//! HTTP/2 requests by Host/`:authority`, forward to a configured upstream base
//! URL, and stream the upstream response back to the client. CONNECT proxying,
//! streaming request bodies, and provider-grade event fusion are intentionally
//! left for follow-up work.

use std::{
    collections::HashMap,
    io::Cursor,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use chrono::Utc;
use futures::{StreamExt, future::poll_fn};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::broadcast,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};

use crate::notification_socket::{ExpectedEventRequest, LlmApiCallData};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const RESPONSE_SUMMARY_BYTES: usize = 500;

/// Route for one intercepted origin host.
#[derive(Debug, Clone)]
pub struct MitmRoute {
    /// Upstream base URL, for example `https://api.anthropic.com`.
    pub upstream_base_url: String,
}

/// Runtime configuration for the raw TLS MITM listener.
#[derive(Clone)]
pub struct TlsMitmConfig {
    /// Local address to bind. Use port 0 in tests to request an OS-assigned port.
    pub listen_addr: SocketAddr,
    /// PEM path for the local CA certificate trusted by the redirected client.
    pub ca_cert_path: PathBuf,
    /// PEM path for the local CA private key used to issue the listener cert.
    pub ca_key_path: PathBuf,
    /// Explicit origin host routing table.
    pub routes: HashMap<String, MitmRoute>,
    /// Optional CA PEM trusted only by the MITM's upstream HTTP client.
    pub upstream_ca_cert_path: Option<PathBuf>,
    /// Optional in-process metadata sink, used by focused integration tests.
    pub capture_tx: Option<broadcast::Sender<MitmCapture>>,
    /// Optional Agent Harbor event sink. When set, the MITM emits an
    /// `ExpectedEventRequest::LlmApiCall` record for each completed request.
    pub event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    /// Optional plaintext artifact directory. When set, the MITM writes
    /// per-exchange request/response header files and exact body bytes for
    /// manual inspection under stable numbered filenames.
    pub plaintext_dir: Option<PathBuf>,
}

/// Metadata captured for a completed MITM exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MitmCapture {
    pub origin_host: String,
    pub upstream_url: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub request_body_bytes: usize,
    pub response_body_bytes: usize,
}

/// Generated local CA material.
#[derive(Debug, Clone)]
pub struct GeneratedCa {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

/// Generated server certificate material signed by a local CA.
#[derive(Debug, Clone)]
pub struct GeneratedServerCertificate {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

/// Bound raw TLS MITM listener.
pub struct TlsMitmProxy {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    routes: Arc<HashMap<String, MitmRoute>>,
    http_client: reqwest::Client,
    capture_tx: Option<broadcast::Sender<MitmCapture>>,
    event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    plaintext_recorder: Option<Arc<PlaintextRecorder>>,
}

impl TlsMitmProxy {
    /// Bind a MITM listener and prepare a single SAN certificate for all
    /// configured route hosts.
    pub async fn bind(config: TlsMitmConfig) -> Result<Self> {
        if config.routes.is_empty() {
            bail!("raw TLS MITM requires at least one route");
        }

        let ca_cert_pem = std::fs::read_to_string(&config.ca_cert_path)
            .with_context(|| format!("read CA cert {}", config.ca_cert_path.display()))?;
        let ca_key_pem = std::fs::read_to_string(&config.ca_key_path)
            .with_context(|| format!("read CA key {}", config.ca_key_path.display()))?;
        let subject_names =
            config.routes.keys().map(|host| normalize_host(host)).collect::<Vec<_>>();
        let server_cert = issue_server_certificate(&ca_cert_pem, &ca_key_pem, &subject_names)
            .context("issue MITM listener certificate")?;
        let ca_der = first_pem_cert_der(&ca_cert_pem).context("decode CA cert PEM")?;

        let mut tls_config =
            ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .context("configure MITM TLS protocol versions")?
                .with_no_client_auth()
                .with_single_cert(
                    vec![
                        CertificateDer::from(server_cert.cert_der),
                        CertificateDer::from(ca_der),
                    ],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_cert.key_der)),
                )
                .context("build MITM TLS server config")?;
        // Prefer the conservative HTTP/1.1 path for agent smoke capture. The
        // HTTP/2 implementation can parse setup traffic, but real agent clients
        // aggressively reset/cancel auxiliary streams and currently expose
        // connection-lifecycle edge cases that are not needed for plaintext MITM
        // capture because the provider APIs all support HTTP/1.1.
        tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let http_client = build_upstream_client(config.upstream_ca_cert_path.as_deref())?;
        let plaintext_recorder = match config.plaintext_dir {
            Some(dir) => Some(Arc::new(PlaintextRecorder::new(dir)?)),
            None => None,
        };
        let listener = TcpListener::bind(config.listen_addr)
            .await
            .with_context(|| format!("bind MITM listener {}", config.listen_addr))?;

        Ok(Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(tls_config)),
            routes: Arc::new(
                config
                    .routes
                    .into_iter()
                    .map(|(host, route)| (normalize_host(&host), route))
                    .collect(),
            ),
            http_client,
            capture_tx: config.capture_tx,
            event_tx: config.event_tx,
            plaintext_recorder,
        })
    }

    /// Return the actual local address. This is useful when binding port 0.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Run the listener until its task is cancelled or the listener errors.
    pub async fn run(self) -> Result<()> {
        loop {
            let (stream, peer_addr) = self.listener.accept().await?;
            let acceptor = self.acceptor.clone();
            let routes = self.routes.clone();
            let http_client = self.http_client.clone();
            let capture_tx = self.capture_tx.clone();
            let event_tx = self.event_tx.clone();
            let plaintext_recorder = self.plaintext_recorder.clone();

            tokio::spawn(async move {
                match acceptor.accept(stream).await {
                    Ok(mut tls_stream) => {
                        let alpn_protocol =
                            tls_stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
                        if let Err(error) = handle_tls_connection(
                            &mut tls_stream,
                            alpn_protocol.as_deref(),
                            routes,
                            http_client,
                            capture_tx,
                            event_tx,
                            plaintext_recorder,
                        )
                        .await
                        {
                            tracing::warn!(%peer_addr, %error, "raw TLS MITM connection failed");
                            if alpn_protocol.as_deref() != Some(b"h2") {
                                let _ =
                                    write_error_response(&mut tls_stream, 502, "Bad Gateway").await;
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%peer_addr, %error, "raw TLS MITM handshake failed");
                    }
                }
            });
        }
    }
}

/// Generate a process/test-scoped local CA.
pub fn generate_ca(common_name: &str) -> Result<GeneratedCa> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, common_name);

    let key_pair = KeyPair::generate().context("generate CA key pair")?;
    let cert = params.self_signed(&key_pair).context("self-sign CA")?;

    Ok(GeneratedCa {
        cert_pem: cert.pem(),
        key_pem: key_pair.serialize_pem(),
        cert_der: cert.der().to_vec(),
        key_der: key_pair.serialize_der(),
    })
}

/// Write generated CA material to a directory as `ca.pem` and `ca-key.pem`.
pub fn write_ca_to_dir(ca: &GeneratedCa, dir: &Path) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let cert_path = dir.join("ca.pem");
    let key_path = dir.join("ca-key.pem");
    std::fs::write(&cert_path, ca.cert_pem.as_bytes())?;
    std::fs::write(&key_path, ca.key_pem.as_bytes())?;
    Ok((cert_path, key_path))
}

/// Issue a server certificate from local CA PEM material.
pub fn issue_server_certificate(
    ca_cert_pem: &str,
    ca_key_pem: &str,
    subject_names: &[String],
) -> Result<GeneratedServerCertificate> {
    if subject_names.is_empty() {
        bail!("server certificate requires at least one subject name");
    }

    let ca_params =
        CertificateParams::from_ca_cert_pem(ca_cert_pem).context("parse CA certificate")?;
    let ca_key = KeyPair::from_pem(ca_key_pem).context("parse CA key")?;
    let ca_cert = ca_params.self_signed(&ca_key).context("reconstruct CA issuer")?;

    let leaf_key = KeyPair::generate().context("generate leaf key")?;
    let mut leaf_params =
        CertificateParams::new(subject_names.to_vec()).context("build leaf params")?;
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .context("sign leaf certificate")?;

    Ok(GeneratedServerCertificate {
        cert_pem: leaf_cert.pem(),
        key_pem: leaf_key.serialize_pem(),
        cert_der: leaf_cert.der().to_vec(),
        key_der: leaf_key.serialize_der(),
    })
}

async fn handle_tls_connection<S>(
    stream: &mut S,
    alpn_protocol: Option<&[u8]>,
    routes: Arc<HashMap<String, MitmRoute>>,
    http_client: reqwest::Client,
    capture_tx: Option<broadcast::Sender<MitmCapture>>,
    event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    plaintext_recorder: Option<Arc<PlaintextRecorder>>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if alpn_protocol == Some(b"h2") {
        return handle_h2_connection(
            stream,
            routes,
            http_client,
            capture_tx,
            event_tx,
            plaintext_recorder,
        )
        .await;
    }

    handle_http11_connection(
        stream,
        routes,
        http_client,
        capture_tx,
        event_tx,
        plaintext_recorder,
    )
    .await
}

async fn handle_http11_connection<S>(
    stream: &mut S,
    routes: Arc<HashMap<String, MitmRoute>>,
    http_client: reqwest::Client,
    capture_tx: Option<broadcast::Sender<MitmCapture>>,
    event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    plaintext_recorder: Option<Arc<PlaintextRecorder>>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = read_http11_request(stream).await?;
    let origin_host = normalize_host(&request.host);
    let route = routes
        .get(&origin_host)
        .ok_or_else(|| anyhow!("no MITM route configured for host {}", origin_host))?;
    let upstream_url = upstream_url(&route.upstream_base_url, &request.target)?;

    let mut builder = upstream_request_builder(
        &http_client,
        &request.method,
        upstream_url.clone(),
        request.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
    )?;
    if !request.body.is_empty() {
        builder = builder.body(request.body.clone());
    }
    let plaintext_exchange = match &plaintext_recorder {
        Some(recorder) => Some(
            recorder
                .start(
                    "HTTP/1.1",
                    &request.method,
                    &request.target,
                    Some(&request.host),
                    request.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
                    &request.body,
                )
                .await
                .context("write plaintext HTTP/1.1 request artifact")?,
        ),
        None => None,
    };

    let response = builder.send().await.context("forward upstream request")?;
    let status = response.status();
    let headers = response.headers().clone();
    let mut plaintext_response_body = match &plaintext_exchange {
        Some(exchange) => Some(
            exchange
                .begin_response("HTTP/1.1", status, &headers)
                .await
                .context("write plaintext HTTP/1.1 response artifact")?,
        ),
        None => None,
    };
    let (response_body_bytes, response_summary) = write_http11_upstream_response_stream(
        stream,
        status,
        &headers,
        response,
        plaintext_response_body.as_mut(),
    )
    .await?;

    let capture = MitmCapture {
        origin_host,
        upstream_url: upstream_url.to_string(),
        method: request.method,
        path: request.target,
        status: status.as_u16(),
        request_body_bytes: request.body.len(),
        response_body_bytes,
    };
    if let Some(tx) = capture_tx {
        let _ = tx.send(capture.clone());
    }
    if let Some(tx) = event_tx {
        let _ = tx.send(ExpectedEventRequest::LlmApiCall(llm_api_call_data(
            &capture,
            &request.body,
            &response_summary,
        )));
    }

    Ok(())
}

async fn handle_h2_connection<S>(
    stream: &mut S,
    routes: Arc<HashMap<String, MitmRoute>>,
    http_client: reqwest::Client,
    capture_tx: Option<broadcast::Sender<MitmCapture>>,
    event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    plaintext_recorder: Option<Arc<PlaintextRecorder>>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut connection = h2::server::handshake(stream).await.context("accept h2 connection")?;

    while let Some(request) = connection.accept().await {
        let (request, respond) = match request {
            Ok(request) => request,
            Err(error) => {
                tracing::warn!(%error, "raw TLS MITM HTTP/2 stream accept failed");
                break;
            }
        };
        let routes = routes.clone();
        let http_client = http_client.clone();
        let capture_tx = capture_tx.clone();
        let event_tx = event_tx.clone();
        let plaintext_recorder = plaintext_recorder.clone();

        tokio::spawn(async move {
            if let Err(error) = handle_h2_request(
                request,
                respond,
                routes,
                http_client,
                capture_tx,
                event_tx,
                plaintext_recorder,
            )
            .await
            {
                tracing::warn!(%error, "raw TLS MITM HTTP/2 stream failed");
            }
        });
    }

    Ok(())
}

async fn handle_h2_request(
    request: http::Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    routes: Arc<HashMap<String, MitmRoute>>,
    http_client: reqwest::Client,
    capture_tx: Option<broadcast::Sender<MitmCapture>>,
    event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    plaintext_recorder: Option<Arc<PlaintextRecorder>>,
) -> Result<()> {
    let (parts, mut body_stream) = request.into_parts();
    let method = parts.method.to_string();
    let target = parts.uri.path_and_query().map(|path| path.as_str()).unwrap_or("/");
    let authority = parts
        .uri
        .authority()
        .map(|authority| authority.as_str())
        .or_else(|| parts.headers.get(http::header::HOST).and_then(|value| value.to_str().ok()))
        .ok_or_else(|| anyhow!("HTTP/2 request is missing :authority"))?;
    let origin_host = normalize_host(authority);
    let request_headers = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect::<Vec<_>>();
    let route = routes
        .get(&origin_host)
        .ok_or_else(|| anyhow!("no MITM route configured for host {}", origin_host))?;
    let upstream_url = upstream_url(&route.upstream_base_url, target)?;

    let mut request_body = Vec::new();
    while let Some(chunk) = body_stream.data().await {
        let chunk = chunk.context("read h2 request body")?;
        if request_body.len() + chunk.len() > MAX_BODY_BYTES {
            bail!("HTTP body exceeds {} bytes", MAX_BODY_BYTES);
        }
        request_body.extend_from_slice(&chunk);
    }

    let mut builder = upstream_request_builder(
        &http_client,
        &method,
        upstream_url.clone(),
        request_headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
    )?;
    if !request_body.is_empty() {
        builder = builder.body(request_body.clone());
    }
    let plaintext_exchange = match &plaintext_recorder {
        Some(recorder) => Some(
            recorder
                .start(
                    "HTTP/2",
                    &method,
                    target,
                    Some(authority),
                    request_headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
                    &request_body,
                )
                .await
                .context("write plaintext HTTP/2 request artifact")?,
        ),
        None => None,
    };

    let response = builder.send().await.context("forward upstream h2 request")?;
    let status = response.status();
    let headers = response.headers().clone();
    let mut response_builder = http::Response::builder().status(status.as_u16());
    for (name, value) in &headers {
        if should_forward_response_header(name.as_str()) {
            response_builder = response_builder.header(name.as_str(), value);
        }
    }
    let response_head = response_builder.body(()).context("build h2 response head")?;
    let mut send_stream =
        respond.send_response(response_head, false).context("send h2 response head")?;
    let mut plaintext_response_body = match &plaintext_exchange {
        Some(exchange) => Some(
            exchange
                .begin_response("HTTP/2", status, &headers)
                .await
                .context("write plaintext HTTP/2 response artifact")?,
        ),
        None => None,
    };
    let (response_body_bytes, response_summary) = send_h2_upstream_response_stream(
        &mut send_stream,
        response,
        plaintext_response_body.as_mut(),
    )
    .await?;

    let capture = MitmCapture {
        origin_host,
        upstream_url: upstream_url.to_string(),
        method,
        path: target.to_string(),
        status: status.as_u16(),
        request_body_bytes: request_body.len(),
        response_body_bytes,
    };
    if let Some(tx) = capture_tx {
        let _ = tx.send(capture.clone());
    }
    if let Some(tx) = event_tx {
        let _ = tx.send(ExpectedEventRequest::LlmApiCall(llm_api_call_data(
            &capture,
            &request_body,
            &response_summary,
        )));
    }

    Ok(())
}

#[derive(Debug)]
struct RawHttpRequest {
    method: String,
    target: String,
    host: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_http11_request<R>(reader: &mut R) -> Result<RawHttpRequest>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if buffer.len() > MAX_HEADER_BYTES {
            bail!("HTTP headers exceed {} bytes", MAX_HEADER_BYTES);
        }
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            bail!("connection closed before HTTP request headers");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = find_header_end(&buffer) {
            break pos;
        }
    };

    let header_bytes = &buffer[..header_end];
    let header_text = std::str::from_utf8(header_bytes).context("HTTP headers are not UTF-8")?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or_else(|| anyhow!("missing request line"))?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts
        .next()
        .ok_or_else(|| anyhow!("missing request method"))?
        .to_string();
    let target = request_parts
        .next()
        .ok_or_else(|| anyhow!("missing request target"))?
        .to_string();
    let version = request_parts.next().ok_or_else(|| anyhow!("missing request version"))?;
    if version != "HTTP/1.1" {
        bail!("raw TLS MITM supports HTTP/1.1 only, got {}", version);
    }

    let mut headers = Vec::new();
    let mut host = None;
    let mut content_length = 0_usize;
    let mut transfer_encoding = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) =
            line.split_once(':').ok_or_else(|| anyhow!("malformed HTTP header line"))?;
        let name = name.trim().to_string();
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("host") {
            host = Some(value.clone());
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value
                .parse::<usize>()
                .with_context(|| format!("invalid content-length {}", value))?;
            if content_length > MAX_BODY_BYTES {
                bail!("HTTP body exceeds {} bytes", MAX_BODY_BYTES);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            transfer_encoding = Some(value.clone());
        }
        headers.push((name, value));
    }
    let body_start = header_end + 4;
    let is_chunked = transfer_encoding
        .as_deref()
        .map(|encoding| encoding.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    let body = if is_chunked {
        read_chunked_http11_body(reader, buffer[body_start..].to_vec()).await?
    } else {
        let mut body = buffer[body_start..].to_vec();
        if body.len() < content_length {
            body.resize(content_length, 0);
            reader
                .read_exact(&mut body[buffer.len() - body_start..])
                .await
                .context("read HTTP request body")?;
        } else {
            body.truncate(content_length);
        }
        body
    };

    let host = host
        .or_else(|| host_from_absolute_target(&target))
        .ok_or_else(|| anyhow!("HTTP/1.1 request is missing Host header"))?;

    Ok(RawHttpRequest {
        method,
        target,
        host,
        headers,
        body,
    })
}

async fn read_chunked_http11_body<R>(reader: &mut R, mut buffer: Vec<u8>) -> Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut body = Vec::new();
    loop {
        let line_end = read_until_crlf(reader, &mut buffer).await?;
        let line = buffer[..line_end].to_vec();
        buffer.drain(..line_end + 2);
        let line = std::str::from_utf8(&line).context("chunk size line is not UTF-8")?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .with_context(|| format!("invalid chunk size {size_text:?}"))?;

        if size == 0 {
            loop {
                let trailer_end = read_until_crlf(reader, &mut buffer).await?;
                buffer.drain(..trailer_end + 2);
                if trailer_end == 0 {
                    return Ok(body);
                }
            }
        }

        if body.len().saturating_add(size) > MAX_BODY_BYTES {
            bail!("HTTP body exceeds {} bytes", MAX_BODY_BYTES);
        }
        ensure_buffered(reader, &mut buffer, size + 2).await?;
        if &buffer[size..size + 2] != b"\r\n" {
            bail!("chunk data is not followed by CRLF");
        }
        body.extend_from_slice(&buffer[..size]);
        buffer.drain(..size + 2);
    }
}

async fn read_until_crlf<R>(reader: &mut R, buffer: &mut Vec<u8>) -> Result<usize>
where
    R: AsyncRead + Unpin,
{
    loop {
        if let Some(pos) = buffer.windows(2).position(|window| window == b"\r\n") {
            return Ok(pos);
        }
        if buffer.len() > MAX_BODY_BYTES {
            bail!("chunked HTTP request metadata exceeds {} bytes", MAX_BODY_BYTES);
        }
        let mut chunk = [0_u8; 4096];
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            bail!("connection closed while reading chunked HTTP request body");
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

async fn ensure_buffered<R>(reader: &mut R, buffer: &mut Vec<u8>, needed: usize) -> Result<()>
where
    R: AsyncRead + Unpin,
{
    while buffer.len() < needed {
        let mut chunk = [0_u8; 4096];
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            bail!("connection closed while reading chunked HTTP request body");
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Ok(())
}

fn upstream_url(base_url: &str, target: &str) -> Result<reqwest::Url> {
    if target.starts_with("http://") || target.starts_with("https://") {
        if let Ok(url) = reqwest::Url::parse(target) {
            return Ok(url);
        }
    }

    let base = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid upstream base URL {}", base_url))?;
    base.join(target)
        .with_context(|| format!("join upstream base {} and target {}", base_url, target))
}

fn upstream_request_builder<'a>(
    http_client: &reqwest::Client,
    method: &str,
    upstream_url: reqwest::Url,
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<reqwest::RequestBuilder> {
    let mut builder = http_client.request(
        reqwest::Method::from_bytes(method.as_bytes())
            .with_context(|| format!("unsupported method {}", method))?,
        upstream_url,
    );
    for (name, value) in headers {
        if should_forward_request_header(name) {
            builder = builder.header(name, value);
        }
    }
    Ok(builder)
}

fn host_from_absolute_target(target: &str) -> Option<String> {
    reqwest::Url::parse(target)
        .ok()
        .and_then(|url| url.host_str().map(ToOwned::to_owned))
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_end_matches('.')
        .split(':')
        .next()
        .unwrap_or(host)
        .to_ascii_lowercase()
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn should_forward_request_header(name: &str) -> bool {
    if name.starts_with(':') {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "host"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn should_forward_response_header(name: &str) -> bool {
    if name.starts_with(':') {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

async fn write_http11_upstream_response_stream<W>(
    writer: &mut W,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    response: reqwest::Response,
    mut plaintext_body: Option<&mut tokio::fs::File>,
) -> Result<(usize, Vec<u8>)>
where
    W: AsyncWrite + Unpin,
{
    let reason = status.canonical_reason().unwrap_or("");
    writer
        .write_all(format!("HTTP/1.1 {} {}\r\n", status.as_u16(), reason).as_bytes())
        .await?;
    writer.write_all(b"transfer-encoding: chunked\r\n").await?;
    writer.write_all(b"connection: close\r\n").await?;
    for (name, value) in headers {
        if should_forward_response_header(name.as_str()) {
            writer.write_all(name.as_str().as_bytes()).await?;
            writer.write_all(b": ").await?;
            writer.write_all(value.as_bytes()).await?;
            writer.write_all(b"\r\n").await?;
        }
    }
    writer.write_all(b"\r\n").await?;

    let mut response_body_bytes = 0_usize;
    let mut response_summary = Vec::new();
    let mut upstream_stream = response.bytes_stream();
    while let Some(chunk) = upstream_stream.next().await {
        let chunk = chunk.context("read upstream response chunk")?;
        response_body_bytes += chunk.len();
        append_response_summary(&mut response_summary, &chunk);
        if let Some(file) = plaintext_body.as_deref_mut() {
            file.write_all(&chunk).await?;
            file.flush().await?;
        }
        writer.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await?;
        writer.write_all(&chunk).await?;
        writer.write_all(b"\r\n").await?;
        writer.flush().await?;
    }
    writer.write_all(b"0\r\n\r\n").await?;
    writer.shutdown().await?;
    Ok((response_body_bytes, response_summary))
}

async fn send_h2_upstream_response_stream(
    send_stream: &mut h2::SendStream<Bytes>,
    response: reqwest::Response,
    mut plaintext_body: Option<&mut tokio::fs::File>,
) -> Result<(usize, Vec<u8>)> {
    let mut response_body_bytes = 0_usize;
    let mut response_summary = Vec::new();
    let mut upstream_stream = response.bytes_stream();
    while let Some(chunk) = upstream_stream.next().await {
        let chunk = chunk.context("read upstream response chunk")?;
        response_body_bytes += chunk.len();
        append_response_summary(&mut response_summary, &chunk);
        if let Some(file) = plaintext_body.as_deref_mut() {
            file.write_all(&chunk).await?;
            file.flush().await?;
        }
        send_h2_data(send_stream, Bytes::copy_from_slice(&chunk), false).await?;
    }
    send_h2_data(send_stream, Bytes::new(), true).await?;
    Ok((response_body_bytes, response_summary))
}

struct PlaintextRecorder {
    dir: PathBuf,
    next_id: AtomicU64,
}

struct PlaintextExchange {
    response_head_path: PathBuf,
    response_body_path: PathBuf,
}

impl PlaintextRecorder {
    fn new(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("create plaintext capture directory {}", dir.display()))?;
        Ok(Self {
            dir,
            next_id: AtomicU64::new(1),
        })
    }

    async fn start<'a>(
        &self,
        protocol: &str,
        method: &str,
        target: &str,
        authority: Option<&str>,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
        body: &[u8],
    ) -> Result<PlaintextExchange> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let prefix = self.dir.join(format!("{id:04}"));
        let request_head_path = prefix.with_extension("request.txt");
        let request_body_path = prefix.with_extension("request.body");
        let response_head_path = prefix.with_extension("response.txt");
        let response_body_path = prefix.with_extension("response.body");

        let mut request_head = String::new();
        request_head.push_str(&format!("{method} {target} {protocol}\r\n"));
        if let Some(authority) = authority {
            request_head.push_str(&format!(":authority: {authority}\r\n"));
        }
        for (name, value) in headers {
            request_head.push_str(name);
            request_head.push_str(": ");
            request_head.push_str(value);
            request_head.push_str("\r\n");
        }
        request_head.push_str("\r\n");

        tokio::fs::write(&request_head_path, request_head).await.with_context(|| {
            format!(
                "write plaintext request head {}",
                request_head_path.display()
            )
        })?;
        tokio::fs::write(&request_body_path, body).await.with_context(|| {
            format!(
                "write plaintext request body {}",
                request_body_path.display()
            )
        })?;

        Ok(PlaintextExchange {
            response_head_path,
            response_body_path,
        })
    }
}

impl PlaintextExchange {
    async fn begin_response(
        &self,
        protocol: &str,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) -> Result<tokio::fs::File> {
        let reason = status.canonical_reason().unwrap_or("");
        let mut response_head = String::new();
        response_head.push_str(&format!("{protocol} {} {reason}\r\n", status.as_u16()));
        for (name, value) in headers {
            response_head.push_str(name.as_str());
            response_head.push_str(": ");
            response_head.push_str(&String::from_utf8_lossy(value.as_bytes()));
            response_head.push_str("\r\n");
        }
        response_head.push_str("\r\n");

        tokio::fs::write(&self.response_head_path, response_head)
            .await
            .with_context(|| {
                format!(
                    "write plaintext response head {}",
                    self.response_head_path.display()
                )
            })?;
        tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.response_body_path)
            .await
            .with_context(|| {
                format!(
                    "open plaintext response body {}",
                    self.response_body_path.display()
                )
            })
    }
}

async fn send_h2_data(
    send_stream: &mut h2::SendStream<Bytes>,
    mut data: Bytes,
    end_stream: bool,
) -> Result<()> {
    if data.is_empty() {
        send_stream.send_data(data, end_stream).context("send final h2 response data")?;
        return Ok(());
    }

    while !data.is_empty() {
        if send_stream.capacity() == 0 {
            send_stream.reserve_capacity(data.len());
            let capacity = poll_fn(|cx| send_stream.poll_capacity(cx))
                .await
                .ok_or_else(|| anyhow!("h2 response stream closed before capacity"))?
                .context("reserve h2 response capacity")?;
            if capacity == 0 {
                continue;
            }
        }

        let len = send_stream.capacity().min(data.len());
        let chunk = data.split_to(len);
        let last_chunk = data.is_empty();
        send_stream
            .send_data(chunk, end_stream && last_chunk)
            .context("send h2 response data")?;
    }

    Ok(())
}

fn append_response_summary(summary: &mut Vec<u8>, chunk: &[u8]) {
    let remaining = RESPONSE_SUMMARY_BYTES.saturating_sub(summary.len());
    if remaining > 0 {
        summary.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
}

async fn write_error_response<W>(writer: &mut W, status: u16, reason: &str) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let body = reason.as_bytes();
    writer
        .write_all(
            format!(
                "HTTP/1.1 {} {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                status,
                reason,
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    writer.write_all(body).await?;
    writer.shutdown().await?;
    Ok(())
}

fn build_upstream_client(upstream_ca_cert_path: Option<&Path>) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().use_rustls_tls();
    if let Some(path) = upstream_ca_cert_path {
        let pem = std::fs::read(path)
            .with_context(|| format!("read upstream CA cert {}", path.display()))?;
        let cert = reqwest::Certificate::from_pem(&pem)
            .with_context(|| format!("parse upstream CA cert {}", path.display()))?;
        builder = builder.add_root_certificate(cert);
    }
    builder.build().context("build upstream HTTP client")
}

fn first_pem_cert_der(pem: &str) -> Result<Vec<u8>> {
    let mut reader = Cursor::new(pem.as_bytes());
    let cert = rustls_pemfile::certs(&mut reader)
        .next()
        .ok_or_else(|| anyhow!("no certificate in PEM"))?
        .context("parse PEM certificate")?;
    Ok(cert.to_vec())
}

fn llm_api_call_data(
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
) -> LlmApiCallData {
    let request_json = serde_json::from_slice::<serde_json::Value>(request_body).ok();
    let model = request_json
        .as_ref()
        .and_then(|value| value.get("model"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let message_count = request_json
        .as_ref()
        .and_then(|value| value.get("messages"))
        .and_then(|value| value.as_array())
        .map(|messages| messages.len() as u32)
        .unwrap_or(0);
    let response_summary =
        String::from_utf8_lossy(response_body).chars().take(500).collect::<String>();
    let response_json = parsed_response_json(response_body);
    let usage = response_json.as_ref().and_then(response_usage_object);
    let input_tokens = usage.and_then(|usage| {
        usage_count(
            usage,
            &["input_tokens", "prompt_tokens", "promptTokenCount"],
        )
    });
    let output_tokens = usage.and_then(|usage| {
        usage_count(
            usage,
            &["output_tokens", "completion_tokens", "candidatesTokenCount"],
        )
    });

    LlmApiCallData {
        session_id: capture.origin_host.as_bytes().to_vec(),
        model: model.as_bytes().to_vec(),
        message_count,
        has_tool_calls: false,
        input_tokens: input_tokens.unwrap_or(0),
        output_tokens: output_tokens.unwrap_or(0),
        raw_usage_json: usage.and_then(|usage| serde_json::to_vec(usage).ok()).unwrap_or_default(),
        response_summary: response_summary.into_bytes(),
        received_at_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64,
    }
}

fn parsed_response_json(response_body: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_slice(response_body).ok().or_else(|| {
        stream_usage_json(response_body).map(|usage| serde_json::json!({ "usage": usage }))
    })
}

fn response_usage_object(response: &serde_json::Value) -> Option<&serde_json::Value> {
    response
        .get("usage")
        .or_else(|| response.get("usageMetadata"))
        .or_else(|| response.get("message").and_then(|message| message.get("usage")))
}

fn usage_count(usage: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| usage.get(*key).and_then(|value| value.as_u64()))
}

fn stream_usage_json(response_body: &[u8]) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(response_body).ok()?;
    let mut merged = serde_json::Map::new();

    for line in text.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };
        merge_stream_usage_object(&event, &mut merged);
    }

    (!merged.is_empty()).then_some(serde_json::Value::Object(merged))
}

fn merge_stream_usage_object(
    event: &serde_json::Value,
    merged: &mut serde_json::Map<String, serde_json::Value>,
) {
    let usage = event
        .get("usage")
        .or_else(|| event.get("usageMetadata"))
        .or_else(|| event.get("message").and_then(|message| message.get("usage")));
    let Some(usage) = usage.and_then(|usage| usage.as_object()) else {
        return;
    };

    for (key, value) in usage {
        merged.insert(key.clone(), value.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_capture() -> MitmCapture {
        MitmCapture {
            origin_host: "api.test.local".to_string(),
            upstream_url: "https://api.test.local/v1/messages".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            status: 200,
            request_body_bytes: 0,
            response_body_bytes: 0,
        }
    }

    #[test]
    fn llm_api_call_data_preserves_detailed_json_usage() {
        let request = br#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
        let response = br#"{
            "usage": {
                "prompt_tokens": 200,
                "completion_tokens": 100,
                "total_tokens": 300,
                "prompt_tokens_details": {
                    "cached_tokens": 120,
                    "audio_tokens": 5
                },
                "completion_tokens_details": {
                    "reasoning_tokens": 40,
                    "audio_tokens": 7,
                    "accepted_prediction_tokens": 8,
                    "rejected_prediction_tokens": 3
                }
            },
            "choices": []
        }"#;

        let data = llm_api_call_data(&test_capture(), request, response);
        assert_eq!(data.input_tokens, 200);
        assert_eq!(data.output_tokens, 100);

        let usage: serde_json::Value =
            serde_json::from_slice(&data.raw_usage_json).expect("raw usage json");
        assert_eq!(usage["total_tokens"], 300);
        assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 120);
        assert_eq!(usage["completion_tokens_details"]["reasoning_tokens"], 40);
        assert_eq!(
            usage["completion_tokens_details"]["accepted_prediction_tokens"],
            8
        );
        assert_eq!(
            usage["completion_tokens_details"]["rejected_prediction_tokens"],
            3
        );
    }

    #[test]
    fn llm_api_call_data_merges_stream_usage_chunks() {
        let request = br#"{"model":"claude-test","messages":[{"role":"user","content":"hi"}]}"#;
        let response = br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":4}}}

event: message_delta
data: {"type":"message_delta","usage":{"output_tokens":3}}

data: [DONE]
"#;

        let data = llm_api_call_data(&test_capture(), request, response);
        assert_eq!(data.input_tokens, 10);
        assert_eq!(data.output_tokens, 3);

        let usage: serde_json::Value =
            serde_json::from_slice(&data.raw_usage_json).expect("raw usage json");
        assert_eq!(usage["input_tokens"], 10);
        assert_eq!(usage["cache_read_input_tokens"], 4);
        assert_eq!(usage["output_tokens"], 3);
    }

    #[tokio::test]
    async fn read_http11_request_decodes_chunked_body() {
        let raw = b"POST /v1/messages HTTP/1.1\r\nhost: api.test.local\r\ntransfer-encoding: chunked\r\n\r\n4\r\nWiki\r\n5;ext=value\r\npedia\r\n0\r\nx-trailer: ignored\r\n\r\n";
        let mut reader = std::io::Cursor::new(raw.to_vec());

        let request = read_http11_request(&mut reader).await.unwrap();

        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/v1/messages");
        assert_eq!(request.host, "api.test.local");
        assert_eq!(request.body, b"Wikipedia");
    }

    #[test]
    fn request_header_forwarding_drops_http2_pseudo_headers() {
        assert!(!should_forward_request_header(":authority"));
        assert!(!should_forward_request_header(":method"));
        assert!(should_forward_request_header("x-goog-api-client"));
    }

    #[test]
    fn upstream_url_preserves_origin_form_paths_with_colons() {
        let url =
            upstream_url("https://cloudcode-pa.googleapis.com", "/v1internal:loadCodeAssist")
                .unwrap();

        assert_eq!(
            url.as_str(),
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );
    }
}
