// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SPIFFE Workload API identity provider.
//!
//! Implements the [`IdentityProvider`] trait by connecting to a SPIRE agent's
//! Workload API Unix domain socket and fetching X.509 SVIDs (SPIFFE Verifiable
//! Identity Documents) for mutual TLS authentication.
//!
//! # Architecture
//!
//! The SPIFFE identity flow:
//!
//! 1. The SPIRE agent runs as a daemon on the node and exposes the Workload
//!    API on a Unix domain socket (typically `/run/spire/sockets/agent.sock`).
//! 2. When `load()` is called, the provider connects to the socket and requests
//!    the default X.509 SVID assigned to this workload.
//! 3. The SPIRE agent identifies the calling workload via kernel-level selectors
//!    (PID, UID, cgroup, etc.) and returns the SVID if the workload is registered.
//! 4. The provider also fetches the trust bundle (CA certificates) for the
//!    workload's trust domain so that peer certificates can be verified.
//! 5. The SVID cert chain, private key, and trust bundle are packaged into
//!    [`TlsMaterials`] for use with `rustls`.
//!
//! # Error Handling
//!
//! The provider maps SPIFFE Workload API errors to descriptive messages:
//!
//! - **Socket not found**: The SPIRE agent socket does not exist at the configured path.
//! - **Permission denied**: The process lacks permission to connect to the socket.
//! - **No SVID available**: The workload is not registered with the SPIRE server,
//!   or the agent has not yet received SVIDs from the server.
//! - **Connection refused**: The SPIRE agent is not running or not accepting connections.
//!
//! # References
//!
//! - SPIFFE Workload API spec: <https://github.com/spiffe/spiffe/blob/main/standards/SPIFFE_Workload_API.md>
//! - SPIRE agent documentation: <https://spiffe.io/docs/latest/deploying/spire_agent/>
//! - rust-spiffe crate: <https://github.com/maxlambrecht/rust-spiffe>

use crate::{IdentityProvider, PeerPolicy, TlsMaterials};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_core::Stream;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use spiffe::workload_api::client::WorkloadApiClient;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::OnceLock;
use tracing::{debug, info, warn};

// =============================================================================
// Test Injection Infrastructure
// =============================================================================

type WorkloadApiResult<T> = std::result::Result<T, spiffe::workload_api::error::WorkloadApiError>;

type WorkloadClientFactory = dyn Fn(&str) -> Pin<Box<dyn Future<Output = WorkloadApiResult<WorkloadApiClient>> + Send>>
    + Send
    + Sync;

static WORKLOAD_API_CLIENT_FACTORY: OnceLock<Arc<WorkloadClientFactory>> = OnceLock::new();

/// Install a custom Workload API client factory for tests.
///
/// This allows tests to supply an in-memory or otherwise sandboxed transport
/// when Unix-domain sockets are unavailable. The factory is called with the
/// endpoint URI and should return a `WorkloadApiClient`.
///
/// # Arguments
///
/// * `factory` - A function that takes an endpoint URI string and returns a
///   future that resolves to a `WorkloadApiClient`.
///
/// # Warning
///
/// This function should only be used in tests. It uses a global static and
/// can only be set once per process. Subsequent calls are ignored.
pub fn set_workload_api_client_factory_for_tests<F, Fut>(factory: F)
where
    F: Fn(&str) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = WorkloadApiResult<WorkloadApiClient>> + Send + 'static,
{
    let _ = WORKLOAD_API_CLIENT_FACTORY.set(Arc::new(move |endpoint| Box::pin(factory(endpoint))));
}

/// Connect to the Workload API, using the test factory if available.
async fn connect_to_workload_api(endpoint: &str, socket_path: &Path) -> Result<WorkloadApiClient> {
    match WORKLOAD_API_CLIENT_FACTORY.get() {
        Some(factory) => factory(endpoint)
            .await
            .context("connect to SPIFFE Workload API via injected client factory"),
        None => WorkloadApiClient::connect_to(endpoint).await.map_err(|e| {
            // Map SPIFFE errors to human-readable messages with actionable context.
            match &e {
                spiffe::workload_api::error::WorkloadApiError::Transport(_) => {
                    anyhow::anyhow!(
                        "failed to connect to SPIFFE Workload API at '{}': {}. \
                         This typically means the SPIRE agent is not running, \
                         the connection was refused, or the socket is unreachable.",
                        socket_path.display(),
                        e
                    )
                }
                spiffe::workload_api::error::WorkloadApiError::PermissionDenied(msg) => {
                    anyhow::anyhow!(
                        "permission denied by SPIFFE Workload API at '{}': {}. \
                         Ensure this workload is registered with the SPIRE server \
                         and the workload selectors match.",
                        socket_path.display(),
                        msg
                    )
                }
                _ => {
                    anyhow::anyhow!(
                        "failed to connect to SPIFFE Workload API at '{}': {}",
                        socket_path.display(),
                        e
                    )
                }
            }
        }),
    }
}

/// Default path to the SPIRE agent's Workload API Unix socket.
///
/// This is the conventional location used by SPIRE in most deployment
/// configurations (Kubernetes, systemd, etc.).
///
/// Reference: <https://spiffe.io/docs/latest/deploying/spire_agent/#agent-configuration>
pub const DEFAULT_SPIFFE_SOCKET_PATH: &str = "/run/spire/sockets/agent.sock";

/// SPIFFE identity provider that fetches X.509 SVIDs from the SPIRE agent's
/// Workload API Unix domain socket.
///
/// This provider connects to the SPIRE agent over a local Unix socket, requests
/// the workload's X.509 SVID (containing the cert chain and private key), and
/// fetches the trust bundle for peer certificate verification.
///
/// # Usage
///
/// ```no_run
/// use ah_identity_provider::spiffe_provider::SpiffeIdentityProvider;
/// use ah_identity_provider::IdentityProvider;
///
/// # async fn example() -> anyhow::Result<()> {
/// let provider = SpiffeIdentityProvider::new(
///     "/run/spire/sockets/agent.sock",
///     Some("spiffe://example.org/ah/access-point".to_string()),
/// );
///
/// let materials = provider.load().await?;
/// println!("Loaded SPIFFE identity with {} certs", materials.cert_chain.len());
/// # Ok(())
/// # }
/// ```
///
/// # Security Considerations
///
/// - The Unix socket should be protected by filesystem permissions so that only
///   authorized workloads can connect.
/// - The SPIRE agent verifies the caller's identity using kernel-level attestation
///   (e.g., Linux PID/UID selectors).
/// - Private key material is held in memory only for the duration needed to
///   construct `TlsMaterials`.
pub struct SpiffeIdentityProvider {
    /// Path to the SPIRE agent's Workload API Unix socket.
    socket_path: PathBuf,

    /// Expected SPIFFE ID of the remote peer (e.g., the access point).
    ///
    /// When set, the resulting `TlsMaterials` will use `PeerPolicy::SpiffeId`
    /// so that the TLS handshake verifies the peer's certificate contains this
    /// SPIFFE ID in its SAN URI extension.
    ///
    /// When `None`, `PeerPolicy::WebPki` is used (standard CA verification only).
    expected_server_id: Option<String>,
}

impl SpiffeIdentityProvider {
    /// Create a new SPIFFE identity provider.
    ///
    /// # Arguments
    ///
    /// * `socket_path` - Path to the SPIRE agent's Workload API Unix socket.
    ///   The spiffe crate expects the endpoint format `"unix:<path>"` (no double
    ///   slash); this provider handles the formatting automatically.
    /// * `expected_server_id` - Optional SPIFFE ID that the remote peer must
    ///   present. If `Some`, the peer policy will be `PeerPolicy::SpiffeId`.
    pub fn new(socket_path: impl Into<PathBuf>, expected_server_id: Option<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
            expected_server_id,
        }
    }

    /// Return the configured socket path.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Return the expected server SPIFFE ID, if configured.
    pub fn expected_server_id(&self) -> Option<&str> {
        self.expected_server_id.as_deref()
    }

    /// Build the endpoint URI string for the spiffe crate's `connect_to()`.
    ///
    /// The spiffe crate expects the format `"unix:<absolute-path>"` (single colon,
    /// no double-slash). For example: `"unix:/run/spire/sockets/agent.sock"`.
    ///
    /// For test injection (TCP-based endpoints), the path is returned as-is.
    ///
    /// Reference: <https://github.com/maxlambrecht/rust-spiffe/blob/main/spiffe/src/workload_api/client.rs>
    fn endpoint_uri(&self) -> String {
        let path = self.socket_path.to_string_lossy();
        if path.starts_with("tcp:") || path.starts_with("tcp://") {
            path.to_string()
        } else {
            format!("unix:{}", self.socket_path.display())
        }
    }

    /// Check if this provider is configured with a TCP endpoint (for tests).
    fn is_tcp_endpoint(&self) -> bool {
        let path = self.socket_path.to_string_lossy();
        path.starts_with("tcp:") || path.starts_with("tcp://")
    }

    /// Pre-flight check: verify the socket path exists and is accessible.
    ///
    /// This provides clear, actionable error messages before attempting the
    /// gRPC connection, which would otherwise produce generic transport errors.
    ///
    /// For TCP endpoints (used in tests), this check is skipped.
    fn preflight_check_socket(&self) -> Result<()> {
        // TCP endpoints are used in tests and do not have a filesystem path to probe.
        if self.is_tcp_endpoint() {
            return Ok(());
        }

        let path = &self.socket_path;

        if !path.exists() {
            bail!(
                "SPIFFE Workload API socket not found at '{}'. \
                 Ensure the SPIRE agent is running and the socket path is correct. \
                 The SPIRE agent typically creates the socket at startup.",
                path.display()
            );
        }

        // Check readability/connectivity by verifying it's a socket (or at least
        // a file we can stat). We don't attempt to connect yet - that happens in
        // the gRPC layer - but we can catch obvious permission issues.
        match std::fs::metadata(path) {
            Ok(meta) => {
                // On Unix, check if it's a socket type
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileTypeExt;
                    if !meta.file_type().is_socket() {
                        bail!(
                            "path '{}' exists but is not a Unix domain socket \
                             (file type: {:?}). Ensure the path points to the \
                             SPIRE agent's Workload API socket.",
                            path.display(),
                            meta.file_type()
                        );
                    }
                }
                let _ = meta; // suppress unused on non-Unix
                debug!(
                    provider = "spiffe",
                    path = %path.display(),
                    "socket path exists and is accessible"
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                bail!(
                    "permission denied when accessing SPIFFE Workload API socket at '{}'. \
                     Ensure this process has read/write access to the socket. \
                     On Linux, this typically requires the process UID/GID to match \
                     the SPIRE agent's configured access controls.",
                    path.display()
                );
            }
            Err(e) => {
                bail!(
                    "failed to access SPIFFE Workload API socket at '{}': {}",
                    path.display(),
                    e
                );
            }
        }

        Ok(())
    }
}

#[async_trait]
impl IdentityProvider for SpiffeIdentityProvider {
    async fn load(&self) -> Result<TlsMaterials> {
        info!(
            provider = "spiffe",
            socket = %self.socket_path.display(),
            expected_server_id = ?self.expected_server_id,
            "loading TLS materials from SPIFFE Workload API"
        );

        // Pre-flight: verify the socket is present and accessible.
        self.preflight_check_socket()?;

        let endpoint = self.endpoint_uri();
        debug!(
            provider = "spiffe",
            endpoint = %endpoint,
            "connecting to SPIFFE Workload API"
        );

        // Connect to the SPIRE agent's Workload API.
        let client = connect_to_workload_api(&endpoint, &self.socket_path).await?;

        debug!(
            provider = "spiffe",
            "connected to SPIFFE Workload API, fetching X.509 SVID"
        );

        // Fetch the default X.509 SVID for this workload.
        //
        // The SPIRE agent selects the SVID based on the calling process's kernel
        // attributes (PID, UID, cgroup, etc.) matched against registered workload
        // entries in the SPIRE server.
        let svid = client.fetch_x509_svid().await.map_err(|e| match &e {
            spiffe::workload_api::error::WorkloadApiError::NoIdentityIssued => {
                anyhow::anyhow!(
                    "no X.509 SVID available from SPIFFE Workload API at '{}'. \
                             This workload may not be registered with the SPIRE server, \
                             or the workload selectors do not match this process. \
                             Verify the registration entry with `spire-server entry list`.",
                    self.socket_path.display()
                )
            }
            spiffe::workload_api::error::WorkloadApiError::EmptyResponse => {
                anyhow::anyhow!(
                    "empty response from SPIFFE Workload API at '{}' when fetching \
                             X.509 SVID. The SPIRE agent may not have received SVIDs from \
                             the SPIRE server yet, or the workload is not registered.",
                    self.socket_path.display()
                )
            }
            _ => {
                anyhow::anyhow!(
                    "failed to fetch X.509 SVID from SPIFFE Workload API at '{}': {}",
                    self.socket_path.display(),
                    e
                )
            }
        })?;

        let spiffe_id = svid.spiffe_id().to_string();
        info!(
            provider = "spiffe",
            spiffe_id = %spiffe_id,
            cert_chain_len = svid.cert_chain().len(),
            "fetched X.509 SVID"
        );

        // Convert the SVID cert chain to rustls DER format.
        //
        // The spiffe crate's `Certificate::as_bytes()` returns the DER-encoded
        // X.509 certificate bytes.
        let cert_chain: Vec<CertificateDer<'static>> = svid
            .cert_chain()
            .iter()
            .map(|cert| CertificateDer::from(cert.as_bytes().to_vec()))
            .collect();

        if cert_chain.is_empty() {
            bail!(
                "SPIFFE SVID for '{}' has an empty certificate chain. \
                 This is unexpected and may indicate a SPIRE server misconfiguration.",
                spiffe_id
            );
        }

        // Convert the private key to rustls DER format.
        //
        // The spiffe crate's `PrivateKey::as_bytes()` returns the DER-encoded
        // PKCS#8 private key bytes.
        let key_bytes = svid.private_key().as_bytes().to_vec();
        let key = PrivateKeyDer::try_from(key_bytes).map_err(|e| {
            anyhow::anyhow!(
                "failed to parse SPIFFE SVID private key as DER for '{}': {}",
                spiffe_id,
                e
            )
        })?;

        debug!(provider = "spiffe", "fetching X.509 trust bundles");

        // Fetch the X.509 trust bundles (CA certificates for peer validation).
        //
        // The trust bundle contains the CA certificates for the workload's trust
        // domain. These are used to verify the peer's certificate chain during TLS
        // handshake.
        let bundles = client
            .fetch_x509_bundles()
            .await
            .context("failed to fetch X.509 trust bundles from SPIFFE Workload API")?;

        // Build the RootCertStore from all trust bundle authorities.
        let mut ca_roots = RootCertStore::empty();
        let mut total_authorities = 0u64;

        for (_trust_domain, bundle) in bundles.iter() {
            for authority in bundle.authorities() {
                let cert_der = CertificateDer::from(authority.as_bytes().to_vec());
                match ca_roots.add(cert_der) {
                    Ok(_) => total_authorities += 1,
                    Err(e) => {
                        // Log but continue: some authority certs may not be usable as
                        // trust anchors (e.g., intermediate certs included by mistake).
                        tracing::warn!(
                            provider = "spiffe",
                            error = %e,
                            "failed to add a SPIFFE trust bundle authority to root store (skipping)"
                        );
                    }
                }
            }
        }

        if total_authorities == 0 {
            bail!(
                "no usable CA certificates found in SPIFFE trust bundles from '{}'. \
                 The SPIRE server may not have configured trust bundle authorities \
                 for this workload's trust domain.",
                self.socket_path.display()
            );
        }

        info!(
            provider = "spiffe",
            spiffe_id = %spiffe_id,
            cert_chain_len = cert_chain.len(),
            ca_authorities = total_authorities,
            "SPIFFE TLS materials loaded successfully"
        );

        // Build the peer policy based on whether an expected server ID was configured.
        let peer_policy = if let Some(ref expected_id) = self.expected_server_id {
            debug!(
                provider = "spiffe",
                expected_server_id = %expected_id,
                "using SPIFFE ID peer policy for server validation"
            );
            PeerPolicy::SpiffeId {
                expected_id: expected_id.clone(),
            }
        } else {
            debug!(
                provider = "spiffe",
                "no expected server ID configured, using WebPki peer policy"
            );
            PeerPolicy::WebPki
        };

        Ok(TlsMaterials {
            cert_chain,
            key,
            ca_roots,
            peer_policy,
        })
    }

    fn name(&self) -> &str {
        "spiffe"
    }

    /// Watch for SVID rotation by subscribing to the SPIFFE Workload API's
    /// streaming RPC (`stream_x509_contexts`).
    ///
    /// The SPIRE agent pushes new X509Contexts whenever SVIDs are renewed
    /// or trust bundles are updated. Each context is converted to
    /// `TlsMaterials` and yielded.
    ///
    /// If the initial connection or stream setup fails, the error is yielded
    /// as the first item and the stream ends, letting the caller (e.g., the
    /// `CertRotationManager`) apply backoff and retry.
    ///
    /// Reference: SPIFFE Workload API spec, Section 5 (X.509-SVID Profile)
    /// <https://github.com/spiffe/spiffe/blob/main/standards/SPIFFE_Workload_API.md>
    fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
        // We need to flatten the async setup into the stream. Use a
        // once-async + stream_concat approach: create a future that
        // resolves to a stream, then flatten it into a single stream.
        // `tokio_stream::once` + `flat_map` does not work cleanly, so
        // we use a channel-based approach instead.
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<TlsMaterials>>(16);
        let socket_path = self.socket_path.clone();
        let expected_server_id = self.expected_server_id.clone();

        // Build the endpoint URI before spawning.
        let endpoint = self.endpoint_uri();
        let is_tcp = self.is_tcp_endpoint();

        // Spawn a task that sets up the stream and forwards items.
        tokio::spawn(async move {
            // Skip preflight check for TCP endpoints (used in tests).
            if !is_tcp {
                if let Err(e) = preflight_check_socket_path(&socket_path) {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }

            if let Err(e) =
                run_spiffe_watch_loop(&endpoint, &socket_path, expected_server_id.as_deref(), &tx)
                    .await
            {
                // If setup fails, send the error and let the stream end.
                let _ = tx.send(Err(e)).await;
            }
        });

        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }
}

// =============================================================================
// SPIFFE Watch Stream
// =============================================================================

/// Pre-flight check for socket path (used in watch task).
fn preflight_check_socket_path(socket_path: &Path) -> Result<()> {
    if !socket_path.exists() {
        bail!(
            "SPIFFE Workload API socket not found at '{}'. \
             Ensure the SPIRE agent is running and the socket path is correct.",
            socket_path.display()
        );
    }
    Ok(())
}

/// Connect to the SPIFFE Workload API's streaming RPC and forward each
/// `X509Context` as `TlsMaterials` into the provided channel.
///
/// This function runs until the stream ends or the channel is closed
/// (receiver dropped). It is spawned as a tokio task from the `watch()`
/// method.
///
/// # Arguments
///
/// * `endpoint` - The endpoint URI to connect to.
/// * `socket_path` - Path to the SPIRE agent's Workload API Unix socket (for error messages).
/// * `expected_server_id` - Optional expected SPIFFE ID for the peer.
/// * `tx` - Channel sender to forward `TlsMaterials` results.
async fn run_spiffe_watch_loop(
    endpoint: &str,
    socket_path: &Path,
    expected_server_id: Option<&str>,
    tx: &tokio::sync::mpsc::Sender<Result<TlsMaterials>>,
) -> Result<()> {
    use tokio_stream::StreamExt;

    debug!(
        provider = "spiffe",
        endpoint = %endpoint,
        "connecting to SPIFFE Workload API for streaming"
    );

    let client = connect_to_workload_api(endpoint, socket_path).await?;

    let mut stream = client.stream_x509_contexts().await.map_err(|e| {
        anyhow::anyhow!(
            "failed to start X.509 context stream from SPIFFE Workload API at '{}': {}",
            socket_path.display(),
            e
        )
    })?;

    let expected_id_owned = expected_server_id.map(|s| s.to_string());

    while let Some(ctx_result) = stream.next().await {
        let materials_result = (|| -> Result<TlsMaterials> {
            let ctx = ctx_result
                .map_err(|e| anyhow::anyhow!("SPIFFE X.509 context stream error: {e}"))?;

            // Extract the default SVID from the context.
            let svid = ctx.default_svid().ok_or_else(|| {
                anyhow::anyhow!(
                    "SPIFFE X.509 context has no default SVID; \
                     the workload may not be registered"
                )
            })?;

            let spiffe_id = svid.spiffe_id().to_string();
            info!(
                provider = "spiffe",
                spiffe_id = %spiffe_id,
                cert_chain_len = svid.cert_chain().len(),
                "received updated X.509 SVID from stream"
            );

            // Convert SVID cert chain to rustls DER format.
            let cert_chain: Vec<CertificateDer<'static>> = svid
                .cert_chain()
                .iter()
                .map(|cert| CertificateDer::from(cert.as_bytes().to_vec()))
                .collect();

            if cert_chain.is_empty() {
                return Err(anyhow::anyhow!(
                    "SPIFFE SVID for '{}' has an empty certificate chain",
                    spiffe_id
                ));
            }

            // Convert private key.
            let key_bytes = svid.private_key().as_bytes().to_vec();
            let key = PrivateKeyDer::try_from(key_bytes).map_err(|e| {
                anyhow::anyhow!(
                    "failed to parse SPIFFE SVID private key for '{}': {}",
                    spiffe_id,
                    e
                )
            })?;

            // Build CA roots from the trust bundle set.
            let mut ca_roots = RootCertStore::empty();
            let bundle_set = ctx.bundle_set();
            let mut total_authorities = 0u64;

            for (_td, bundle) in bundle_set.iter() {
                for authority in bundle.authorities() {
                    let cert_der = CertificateDer::from(authority.as_bytes().to_vec());
                    match ca_roots.add(cert_der) {
                        Ok(_) => total_authorities += 1,
                        Err(e) => {
                            warn!(
                                provider = "spiffe",
                                error = %e,
                                "failed to add SPIFFE trust bundle authority (skipping)"
                            );
                        }
                    }
                }
            }

            if total_authorities == 0 {
                return Err(anyhow::anyhow!(
                    "no usable CA certificates in SPIFFE trust bundles for '{}' stream update",
                    spiffe_id
                ));
            }

            // Build peer policy.
            let peer_policy = match &expected_id_owned {
                Some(id) => PeerPolicy::SpiffeId {
                    expected_id: id.clone(),
                },
                None => PeerPolicy::WebPki,
            };

            Ok(TlsMaterials {
                cert_chain,
                key,
                ca_roots,
                peer_policy,
            })
        })();

        // Forward the result; stop if the channel is closed.
        if tx.send(materials_result).await.is_err() {
            debug!(
                provider = "spiffe",
                "watch channel closed, stopping SPIFFE stream loop"
            );
            break;
        }
    }

    Ok(())
}

// =============================================================================
// Conversion helpers (public for testing)
// =============================================================================

/// Convert SPIFFE SVID certificate chain bytes to rustls `CertificateDer`.
///
/// This is a pure conversion function that can be unit-tested without any
/// network I/O. Each input byte slice is expected to be a valid DER-encoded
/// X.509 certificate.
pub fn svid_certs_to_der(cert_bytes: &[&[u8]]) -> Vec<CertificateDer<'static>> {
    cert_bytes.iter().map(|b| CertificateDer::from(b.to_vec())).collect()
}

/// Convert SPIFFE private key bytes (PKCS#8 DER) to rustls `PrivateKeyDer`.
///
/// Returns an error if the bytes do not represent a valid PKCS#8 or PKCS#1
/// private key.
pub fn svid_key_to_der(key_bytes: &[u8]) -> Result<PrivateKeyDer<'static>> {
    PrivateKeyDer::try_from(key_bytes.to_vec()).map_err(|e| {
        anyhow::anyhow!(
            "failed to convert SPIFFE private key bytes to rustls PrivateKeyDer: {}",
            e
        )
    })
}

/// Build a `RootCertStore` from raw DER-encoded CA certificate byte slices.
///
/// Returns the store along with a count of successfully added authorities.
/// Certificates that fail to add are logged and skipped (this can happen if
/// a non-CA certificate is mistakenly included in a trust bundle).
pub fn build_root_store_from_der(ca_cert_bytes: &[&[u8]]) -> Result<(RootCertStore, usize)> {
    let mut store = RootCertStore::empty();
    let mut added = 0usize;

    for cert_bytes in ca_cert_bytes {
        let cert_der = CertificateDer::from(cert_bytes.to_vec());
        match store.add(cert_der) {
            Ok(_) => added += 1,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "failed to add certificate to root store (skipping)"
                );
            }
        }
    }

    if added == 0 && !ca_cert_bytes.is_empty() {
        bail!(
            "none of the {} CA certificates could be added to the root store",
            ca_cert_bytes.len()
        );
    }

    Ok((store, added))
}
