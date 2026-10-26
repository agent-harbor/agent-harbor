// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `tls` broker: an opaque stream to a TLS server that requires a client
//! certificate. The broker is the TLS client and presents the certificate the
//! credential holds; the session speaks the inner protocol in the clear over
//! its loopback hop.
//!
//! The stream is opaque, so the broker cannot enforce `read-only`, an
//! allowlist or a budget, and the configuration refuses those keys on a
//! `tls` endpoint. What it does enforce: the session's identity (the first
//! line a client sends is `AhSessionToken <token>`, at most 8 KiB and within
//! 10 seconds), the governing-set join before any byte is relayed, the
//! server's certificate and name, and an audit record of each connection
//! with the bytes it relayed. A refused connection gets one line,
//! `AH-REFUSED <reason>`, and is closed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_config_types::data_sources::{EndpointSource, EndpointUpstream};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::gate::{AuditEvent, AuditKind, SessionGate};
use crate::secret::Secret;

/// The longest preamble line accepted.
const MAX_PREAMBLE: u64 = 8 * 1024;
/// How long a client may take to send it.
const PREAMBLE_TIMEOUT: Duration = Duration::from_secs(10);

/// One endpoint's `tls` broker.
pub(crate) struct TlsBroker {
    endpoint: Arc<EndpointSource>,
    gate: Arc<dyn SessionGate>,
    joined: Arc<AtomicBool>,
    config: Arc<rustls::ClientConfig>,
}

impl TlsBroker {
    pub(crate) fn new(
        endpoint: Arc<EndpointSource>,
        secret: Secret,
        gate: Arc<dyn SessionGate>,
        joined: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let config =
            crate::tls_client::client_config(endpoint.upstream_ca.as_deref(), Some(&secret), &[])
                .map_err(|e| e.to_string())?;
        // The key now lives in the rustls configuration; the PEM text is
        // dropped (and zeroed) here.
        drop(secret);
        Ok(Self {
            endpoint,
            gate,
            joined,
            config,
        })
    }

    fn event(&self, kind: AuditKind, admitted: bool, reason: &'static str) -> AuditEvent {
        AuditEvent::new(kind, &self.endpoint.source, "tls", admitted, reason)
    }

    async fn refuse(&self, stream: &mut TcpStream, reason: &'static str, message: &str) {
        let _ = self.gate.audit(&self.event(AuditKind::Connection, false, reason)).await;
        let line = format!(
            "AH-REFUSED {reason}: {}\r\n",
            message.replace(['\r', '\n'], " ")
        );
        let _ = stream.write_all(line.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    pub(crate) async fn serve(self: Arc<Self>, stream: TcpStream) {
        let _ = stream.set_nodelay(true);
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        let read = tokio::time::timeout(PREAMBLE_TIMEOUT, async {
            let mut limited = (&mut reader).take(MAX_PREAMBLE);
            limited.read_until(b'\n', &mut line).await
        })
        .await;
        // Whatever the client sent after the preamble stays in the buffer
        // and is relayed first.
        let buffered = reader.buffer().to_vec();
        let mut client = reader.into_inner();
        let token = match read {
            Ok(Ok(_)) if line.ends_with(b"\n") => std::str::from_utf8(&line)
                .ok()
                .map(|line| line.trim_end_matches(['\r', '\n']))
                .and_then(|line| line.strip_prefix(crate::SESSION_TOKEN_SCHEME))
                .and_then(|rest| rest.strip_prefix(' '))
                .map(|token| token.trim().to_string()),
            _ => None,
        };
        let Some(token) = token.filter(|token| !token.is_empty()) else {
            self.refuse(
                &mut client,
                "data-auth-required",
                "send `AhSessionToken $AH_SESSION_TOKEN` as the first line",
            )
            .await;
            return;
        };
        if let Err(refusal) = self.gate.authenticate(&token).await {
            self.refuse(&mut client, refusal.code, &refusal.message).await;
            return;
        }
        if !self.joined.load(Ordering::Acquire) {
            if let Err(refusal) = self.gate.first_use().await {
                self.refuse(&mut client, refusal.code, &refusal.message).await;
                return;
            }
            self.joined.store(true, Ordering::Release);
        }
        if let Err(refusal) =
            self.gate.audit(&self.event(AuditKind::Connection, true, "session-token")).await
        {
            self.refuse(&mut client, "audit-unavailable", &refusal.message).await;
            return;
        }
        let EndpointUpstream::Tls { host, port } = &self.endpoint.upstream else {
            return;
        };
        let upstream = async {
            let tcp = TcpStream::connect((host.as_str(), *port))
                .await
                .map_err(|error| format!("the upstream is unreachable: {}", error.kind()))?;
            let _ = tcp.set_nodelay(true);
            let name = crate::tls_client::server_name(host).map_err(|e| e.to_string())?;
            tokio_rustls::TlsConnector::from(self.config.clone())
                .connect(name, tcp)
                .await
                .map_err(|error| format!("the upstream's TLS handshake failed: {error}"))
        }
        .await;
        let mut upstream = match upstream {
            Ok(upstream) => upstream,
            Err(message) => {
                self.refuse(&mut client, "upstream-unavailable", &message).await;
                return;
            }
        };
        let mut relayed: u64 = 0;
        if !buffered.is_empty() {
            if upstream.write_all(&buffered).await.is_err() {
                return;
            }
            relayed += buffered.len() as u64;
        }
        let copied = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        let (sent, received) = copied.unwrap_or((0, 0));
        let mut event = self.event(AuditKind::Usage, true, "relayed");
        event.bytes = Some(relayed + sent + received);
        if let Err(error) = self.gate.audit(&event).await {
            tracing::error!(%error, "endpoint broker: a usage record could not be written");
        }
    }
}
