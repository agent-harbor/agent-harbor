// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting and stopping one session's broker for one endpoint.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ah_config_types::data_sources::{EndpointProtocol, EndpointSource, EndpointUpstream};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::budget::EndpointLedger;
use crate::gate::SessionGate;
use crate::policy::OperationPolicy;
use crate::secret::Secret;

/// How a broker listens.
#[derive(Debug, Clone)]
pub struct BrokerOptions {
    /// The address to listen on: loopback, an ephemeral port by default.
    /// The sandbox reaches it as a per-port exception.
    pub listen: SocketAddr,
}

impl Default for BrokerOptions {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        }
    }
}

/// Why a broker could not start. Messages never contain the credential.
#[derive(Debug, thiserror::Error)]
pub enum BrokerError {
    #[error("the {0} broker is not supported")]
    Unsupported(&'static str),
    #[error("the broker could not listen: {0}")]
    Listen(std::io::Error),
    #[error("the broker's TLS configuration failed: {0}")]
    Tls(String),
    #[error("the broker is not running inside a Tokio runtime")]
    NoRuntime,
    #[error("the endpoint's credential is empty")]
    EmptyCredential,
}

/// A running broker. Dropping it (or [`Self::shutdown`]) stops the listener
/// and every connection it serves.
pub struct BrokerHandle {
    local_addr: SocketAddr,
    url: String,
    source: String,
    tasks: Option<tokio::task::AbortHandle>,
}

impl std::fmt::Debug for BrokerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrokerHandle")
            .field("source", &self.source)
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl BrokerHandle {
    /// The listening address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The secret-free connection URL the session gets
    /// (`postgres://127.0.0.1:<port>/<database>`, `http://127.0.0.1:<port>`,
    /// `tcp://127.0.0.1:<port>`).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// `endpoint:<name>`.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Stop the listener and every connection.
    pub fn shutdown(&mut self) {
        if let Some(tasks) = self.tasks.take() {
            tasks.abort();
        }
    }
}

impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The broker of one endpoint for one session.
pub struct EndpointBroker;

impl EndpointBroker {
    /// Start a broker for `endpoint`, presenting `secret` upstream, serving
    /// the session `gate` describes.
    ///
    /// # Errors
    ///
    /// An unsupported protocol, an empty credential, a TLS configuration
    /// that cannot be built (an unreadable `upstream-ca`, a client
    /// certificate credential that is not PEM), or a listener that cannot
    /// bind. Must be called inside a Tokio runtime.
    pub fn start(
        endpoint: EndpointSource,
        secret: Secret,
        gate: Arc<dyn SessionGate>,
        options: BrokerOptions,
    ) -> Result<BrokerHandle, BrokerError> {
        if secret.is_empty() {
            return Err(BrokerError::EmptyCredential);
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| BrokerError::NoRuntime)?;
        let std_listener =
            std::net::TcpListener::bind(options.listen).map_err(BrokerError::Listen)?;
        std_listener.set_nonblocking(true).map_err(BrokerError::Listen)?;
        let local_addr = std_listener.local_addr().map_err(BrokerError::Listen)?;
        let endpoint = Arc::new(endpoint);
        let source = endpoint.source.clone();
        // Only the postgres broker counts rows; elsewhere the row dimension
        // never refuses.
        let mut budget = endpoint.budget;
        if endpoint.protocol != EndpointProtocol::Postgres {
            budget.rows_per_hour = u64::MAX;
        }
        let ledger = Arc::new(EndpointLedger::new(budget));
        let joined = Arc::new(AtomicBool::new(false));
        let tls_mode = endpoint.upstream_tls;
        let ca = endpoint.upstream_ca.clone();
        let url;
        let serve: Arc<dyn Fn(tokio::net::TcpStream) -> boxed::ConnectionFuture + Send + Sync> =
            match endpoint.protocol {
                EndpointProtocol::Postgres => {
                    let database = match &endpoint.upstream {
                        EndpointUpstream::Postgres { database, .. } => database.clone(),
                        _ => String::new(),
                    };
                    url = format!("postgres://{local_addr}/{}", url_path_segment(&database));
                    let tls = match tls_mode {
                        ah_config_types::data_sources::UpstreamTlsMode::Verify => Some(
                            crate::tls_client::client_config(ca.as_deref(), None, &[])
                                .map_err(|e| BrokerError::Tls(e.to_string()))?,
                        ),
                        ah_config_types::data_sources::UpstreamTlsMode::Disable => None,
                    };
                    let broker = Arc::new(crate::pg::PgBroker {
                        policy: Arc::new(OperationPolicy::new(&endpoint, true)),
                        endpoint: endpoint.clone(),
                        secret,
                        gate,
                        ledger,
                        joined,
                        tls,
                    });
                    Arc::new(move |stream| {
                        let broker = broker.clone();
                        Box::pin(async move { broker.serve(stream).await })
                    })
                }
                EndpointProtocol::Http | EndpointProtocol::Grpc => {
                    url = format!("http://{local_addr}");
                    let broker = Arc::new(
                        crate::http::HttpBroker::new(
                            endpoint.clone(),
                            secret,
                            gate,
                            ledger,
                            joined,
                        )
                        .map_err(|e| BrokerError::Tls(e.to_string()))?,
                    );
                    Arc::new(move |stream| {
                        let broker = broker.clone();
                        Box::pin(async move { broker.serve(stream).await })
                    })
                }
                EndpointProtocol::Tls => {
                    url = format!("tcp://{local_addr}");
                    let broker = Arc::new(
                        crate::tls::TlsBroker::new(endpoint.clone(), secret, gate, joined)
                            .map_err(|e| BrokerError::Tls(e.to_string()))?,
                    );
                    Arc::new(move |stream| {
                        let broker = broker.clone();
                        Box::pin(async move { broker.serve(stream).await })
                    })
                }
                EndpointProtocol::Mysql => return Err(BrokerError::Unsupported("mysql")),
                EndpointProtocol::Redis => return Err(BrokerError::Unsupported("redis")),
            };
        let accept_source = source.clone();
        let accept = runtime.spawn(async move {
            let listener = match TcpListener::from_std(std_listener) {
                Ok(listener) => listener,
                Err(error) => {
                    tracing::error!(source = %accept_source, %error, "endpoint broker: the listener failed");
                    return;
                }
            };
            // Connections live in this set, so aborting the accept task
            // aborts them all.
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _peer)) => {
                            connections.spawn(serve(stream));
                        }
                        Err(error) => {
                            tracing::warn!(source = %accept_source, %error, "endpoint broker: accept failed");
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    },
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        tracing::info!(source = %source, %local_addr, "endpoint broker: listening");
        Ok(BrokerHandle {
            local_addr,
            url,
            source,
            tasks: Some(accept.abort_handle()),
        })
    }
}

/// Percent-encode a database name for a URL path segment.
fn url_path_segment(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A boxed connection future (a local alias rather than a dependency).
mod boxed {
    pub type ConnectionFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
}
