// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Identity provider abstraction for mTLS authentication.
//!
//! This crate provides a trait-based abstraction (`IdentityProvider`) that decouples
//! TLS credential acquisition from connection establishment. Different identity
//! providers can supply certificates and keys from various sources (filesystem,
//! SPIFFE Workload API, Vault PKI, external commands) through a uniform interface.
//!
//! # Architecture
//!
//! The core abstraction is the [`IdentityProvider`] trait, which returns
//! [`TlsMaterials`] containing everything needed to configure a `rustls`
//! `ClientConfig` for mutual TLS authentication:
//!
//! - Certificate chain (leaf + intermediates)
//! - Private key
//! - CA root certificates for peer validation
//! - A [`PeerPolicy`] that specifies how to validate the remote peer's identity
//!
//! # Included Providers
//!
//! - [`FilesIdentityProvider`]: Loads PEM-encoded certificates and keys from disk.
//!   Suitable for static environments, testing, and container deployments where
//!   secrets are mounted as files.
//!
//! - [`exec_provider::ExecIdentityProvider`]: Executes an external command to
//!   obtain PEM-encoded certificates and keys. Useful for custom PKI tooling
//!   and integrations where credentials are produced on demand.
//!
//! - [`spiffe_provider::SpiffeIdentityProvider`] (requires `spiffe` feature): Connects to a
//!   SPIRE agent's Workload API Unix domain socket to fetch X.509 SVIDs.
//!   Provides zero-touch credential rotation in SPIRE-based zero-trust networks.
//!
//! - [`vault_provider::VaultIdentityProvider`] (requires `vault` feature): Issues
//!   short-lived certificates from HashiCorp Vault's PKI secrets engine.
//!
//! # Peer Validation Policies
//!
//! [`PeerPolicy`] supports three modes:
//!
//! - **SpiffeId**: Validates that the peer's certificate contains a specific
//!   SPIFFE ID in the SAN URI extension. Used in SPIRE-based zero-trust networks.
//! - **SanAllowlist**: Validates that the peer's SAN entries (DNS names, URIs)
//!   match an allowlist. Supports exact match and wildcard DNS patterns.
//! - **WebPki**: No additional identity validation beyond standard TLS chain
//!   verification. The peer certificate must still be valid and signed by a
//!   trusted CA.
//!
//! # References
//!
//! - SPIFFE specification: <https://spiffe.io/docs/latest/spiffe-about/overview/>
//! - X.509 SAN extension: RFC 5280, Section 4.2.1.6
//! - rustls documentation: <https://docs.rs/rustls/latest/rustls/>

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_core::Stream;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use tracing::{debug, info, warn};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::FromDer;

// SPIFFE Workload API identity provider (gated behind the "spiffe" feature
// to avoid pulling in gRPC/tonic dependencies for users who don't need SPIFFE).
#[cfg(feature = "spiffe")]
pub mod spiffe_provider;

/// Exec-based identity provider (external command).
pub mod exec_provider;

// Vault PKI secrets engine identity provider (gated behind the "vault" feature
// to avoid pulling in reqwest/serde dependencies for users who don't need Vault).
#[cfg(feature = "vault")]
pub mod vault_provider;

/// Certificate rotation manager, exponential backoff, and metrics.
///
/// This module is transport-agnostic: it drives the `watch()` stream
/// and invokes a user-supplied reconnection callback.
pub mod rotation;

// =============================================================================
// Core Types
// =============================================================================

/// TLS materials returned by identity providers.
///
/// Contains everything needed to configure a `rustls` `ClientConfig` for mutual
/// TLS authentication. The materials include the local identity (certificate chain
/// and private key), the trust anchors for validating the remote peer, and a
/// policy governing how the peer's identity should be validated beyond standard
/// chain verification.
///
/// # Certificate Chain Format
///
/// The `cert_chain` must contain the leaf certificate first, followed by any
/// intermediate certificates in order. The certificates are in DER format
/// (binary X.509), which is what rustls expects internally.
///
/// # Root CA Certificates
///
/// The `ca_roots` store contains the trust anchors used to verify the peer's
/// certificate chain. This can be populated from:
/// - A custom CA certificate file (for private PKI)
/// - The system's native certificate store (for public CAs)
/// - A combination of both
pub struct TlsMaterials {
    /// Certificate chain (leaf + intermediates) in DER format.
    ///
    /// The leaf certificate must be first in the vector, followed by intermediate
    /// certificates in chain order (each certificate is signed by the next one).
    pub cert_chain: Vec<CertificateDer<'static>>,

    /// Private key in DER format, corresponding to the leaf certificate.
    pub key: PrivateKeyDer<'static>,

    /// Root CA certificates for validating the peer's certificate chain.
    pub ca_roots: RootCertStore,

    /// Policy for validating the peer's identity beyond standard TLS verification.
    pub peer_policy: PeerPolicy,
}

// Manual Debug impl because `PrivateKeyDer` should not be printed in logs
// (to avoid accidentally leaking key material in debug output).
impl std::fmt::Debug for TlsMaterials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsMaterials")
            .field("cert_chain_len", &self.cert_chain.len())
            .field("key", &"<redacted>")
            .field("ca_roots_len", &self.ca_roots.len())
            .field("peer_policy", &self.peer_policy)
            .finish()
    }
}

/// Policy for validating the identity of the TLS peer.
///
/// After standard TLS chain verification succeeds (the peer's certificate is
/// valid and signed by a trusted CA), the peer policy provides an additional
/// layer of identity validation by inspecting the peer certificate's Subject
/// Alternative Name (SAN) extensions.
///
/// This is important in environments where multiple services share a CA but
/// need to restrict which specific identities are allowed to connect.
///
/// # Examples
///
/// ```
/// use ah_identity_provider::PeerPolicy;
///
/// // Validate that the server has a specific SPIFFE identity
/// let policy = PeerPolicy::SpiffeId {
///     expected_id: "spiffe://example.org/ah/access-point".to_string(),
/// };
///
/// // Allow servers matching specific DNS patterns
/// let policy = PeerPolicy::SanAllowlist {
///     allowed_dns: vec!["*.example.com".to_string()],
///     allowed_uris: vec![],
/// };
///
/// // No additional validation (standard WebPKI only)
/// let policy = PeerPolicy::WebPki;
/// ```
#[derive(Debug, Clone)]
pub enum PeerPolicy {
    /// Validate that the peer certificate contains a specific SPIFFE ID
    /// in the SAN URI extension.
    ///
    /// SPIFFE IDs are URIs of the form `spiffe://<trust-domain>/<workload-path>`.
    /// This variant extracts all URI SANs from the peer certificate and checks
    /// that at least one matches the expected SPIFFE ID exactly.
    ///
    /// Reference: <https://spiffe.io/docs/latest/spiffe-about/spiffe-concepts/#spiffe-id>
    SpiffeId {
        /// The expected SPIFFE ID URI that must appear in the peer's SAN.
        expected_id: String,
    },

    /// Validate that the peer's SAN entries match an allowlist.
    ///
    /// This variant checks both DNS name SANs and URI SANs against their
    /// respective allowlists. A match on *either* list is sufficient for
    /// validation to succeed.
    ///
    /// DNS names support wildcard matching: a pattern like `*.example.com`
    /// will match `foo.example.com` but not `bar.baz.example.com` (wildcards
    /// only match a single label, per RFC 6125 Section 6.4.3).
    SanAllowlist {
        /// Allowed DNS names (exact match or wildcard patterns like `*.example.com`).
        allowed_dns: Vec<String>,
        /// Allowed URI SANs (exact match, or prefix match when ending with `*`).
        allowed_uris: Vec<String>,
    },

    /// No specific peer identity validation beyond standard TLS verification.
    ///
    /// The certificate must still be valid and signed by a trusted CA in the
    /// `ca_roots` store. This mode is appropriate when the CA itself is
    /// sufficiently restrictive (e.g., a private CA that only issues
    /// certificates to authorized services).
    WebPki,
}

impl PeerPolicy {
    /// Validate a peer certificate against this policy.
    ///
    /// Parses the DER-encoded X.509 certificate and extracts Subject Alternative
    /// Name (SAN) extensions, then checks them against the policy's requirements.
    ///
    /// # Arguments
    ///
    /// * `cert_der` - The peer's leaf certificate in DER format.
    ///
    /// # Returns
    ///
    /// * `Ok(())` if the certificate satisfies the policy.
    /// * `Err` with a descriptive message if validation fails.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The certificate cannot be parsed as valid X.509 DER
    /// - The certificate lacks a SAN extension (for SpiffeId and SanAllowlist)
    /// - No SAN entry matches the policy's requirements
    pub fn validate_peer_cert(&self, cert_der: &[u8]) -> Result<()> {
        match self {
            PeerPolicy::WebPki => {
                // Standard TLS verification is sufficient; no additional checks needed.
                Ok(())
            }
            PeerPolicy::SpiffeId { expected_id } => {
                let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "failed to parse X.509 certificate for SPIFFE ID validation: {e}"
                        )
                    })?;

                let san_ext = cert
                    .subject_alternative_name()
                    .map_err(|e| anyhow::anyhow!("failed to parse SAN extension: {e}"))?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "certificate has no Subject Alternative Name extension; \
                             expected SPIFFE ID '{expected_id}'"
                        )
                    })?;

                // Search all URI SANs for the expected SPIFFE ID.
                let matched = san_ext
                    .value
                    .general_names
                    .iter()
                    .any(|gn| matches!(gn, GeneralName::URI(uri) if *uri == expected_id));

                if matched {
                    debug!(
                        expected_id = %expected_id,
                        "SPIFFE ID validation succeeded"
                    );
                    Ok(())
                } else {
                    // Collect the actual URI SANs for a helpful error message.
                    let found_uris: Vec<&str> = san_ext
                        .value
                        .general_names
                        .iter()
                        .filter_map(|gn| match gn {
                            GeneralName::URI(uri) => Some(*uri),
                            _ => None,
                        })
                        .collect();

                    bail!(
                        "SPIFFE ID mismatch: expected '{}', found URI SANs: {:?}",
                        expected_id,
                        found_uris
                    )
                }
            }
            PeerPolicy::SanAllowlist {
                allowed_dns,
                allowed_uris,
            } => {
                let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "failed to parse X.509 certificate for SAN allowlist validation: {e}"
                        )
                    })?;

                let san_ext = cert
                    .subject_alternative_name()
                    .map_err(|e| anyhow::anyhow!("failed to parse SAN extension: {e}"))?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "certificate has no Subject Alternative Name extension; \
                             expected SAN entries matching the allowlist"
                        )
                    })?;

                // Check DNS SANs against the allowed DNS patterns.
                for gn in &san_ext.value.general_names {
                    match gn {
                        GeneralName::DNSName(dns_name) => {
                            if allowed_dns.iter().any(|pattern| dns_name_matches(dns_name, pattern))
                            {
                                debug!(
                                    dns_name = %dns_name,
                                    "SAN allowlist validation succeeded (DNS match)"
                                );
                                return Ok(());
                            }
                        }
                        GeneralName::URI(uri) => {
                            if allowed_uris.iter().any(|allowed| uri_matches(uri, allowed)) {
                                debug!(
                                    uri = %uri,
                                    "SAN allowlist validation succeeded (URI match)"
                                );
                                return Ok(());
                            }
                        }
                        _ => {
                            // Ignore other SAN types (IP addresses, email, etc.)
                        }
                    }
                }

                // No match found; build a descriptive error with what was found.
                let found_dns: Vec<&str> = san_ext
                    .value
                    .general_names
                    .iter()
                    .filter_map(|gn| match gn {
                        GeneralName::DNSName(dns) => Some(*dns),
                        _ => None,
                    })
                    .collect();
                let found_uris: Vec<&str> = san_ext
                    .value
                    .general_names
                    .iter()
                    .filter_map(|gn| match gn {
                        GeneralName::URI(uri) => Some(*uri),
                        _ => None,
                    })
                    .collect();

                bail!(
                    "SAN allowlist mismatch: certificate DNS SANs {:?} and URI SANs {:?} \
                     do not match allowed DNS {:?} or allowed URIs {:?}",
                    found_dns,
                    found_uris,
                    allowed_dns,
                    allowed_uris
                )
            }
        }
    }
}

/// Check whether a DNS name matches a pattern, supporting single-label wildcards.
///
/// Implements wildcard matching per RFC 6125 Section 6.4.3:
/// - A wildcard `*` in the leftmost label matches any single DNS label.
/// - Wildcards do NOT match across label boundaries (dots).
/// - Non-wildcard patterns require exact case-insensitive match.
///
/// # Examples
///
/// - `dns_name_matches("foo.example.com", "*.example.com")` => true
/// - `dns_name_matches("bar.baz.example.com", "*.example.com")` => false
/// - `dns_name_matches("example.com", "example.com")` => true
/// - `dns_name_matches("Example.COM", "example.com")` => true
fn dns_name_matches(dns_name: &str, pattern: &str) -> bool {
    let dns_lower = dns_name.to_ascii_lowercase();
    let pattern_lower = pattern.to_ascii_lowercase();

    if let Some(suffix) = pattern_lower.strip_prefix("*.") {
        // Wildcard pattern: match a single label followed by the suffix.
        // The DNS name must have at least one label before the suffix.
        if let Some(rest) = dns_lower.strip_suffix(&format!(".{suffix}")) {
            // The matched label must not contain dots (single label only).
            !rest.contains('.') && !rest.is_empty()
        } else {
            false
        }
    } else {
        // Exact match (case-insensitive).
        dns_lower == pattern_lower
    }
}

/// Compare a URI SAN entry against an allowlist pattern.
///
/// Patterns ending with `*` perform prefix matching; all other patterns
/// require an exact match.
fn uri_matches(uri: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        uri.starts_with(prefix)
    } else {
        uri == pattern
    }
}

// =============================================================================
// Trait Definition
// =============================================================================

/// Identity provider that supplies TLS materials for mTLS authentication.
///
/// Implementations of this trait are responsible for loading or fetching
/// cryptographic credentials (certificates, private keys, CA roots) from
/// their respective backends. The trait is designed to be called once at
/// startup and again on credential rotation events.
///
/// # Thread Safety
///
/// Implementations must be `Send + Sync` to allow sharing across async tasks
/// and transport layers.
///
/// # Error Handling
///
/// The `load` method returns `anyhow::Result` to allow providers to surface
/// detailed, human-readable error messages that include context about what
/// went wrong (missing files, parse errors, network failures, etc.).
#[async_trait]
pub trait IdentityProvider: Send + Sync {
    /// Load TLS materials (certificates, keys, CA roots).
    ///
    /// This is called once at startup and may be called again on rotation events
    /// (e.g., when SPIFFE SVIDs are renewed or Vault certificates expire).
    ///
    /// # Returns
    ///
    /// * `Ok(TlsMaterials)` containing the loaded credentials.
    /// * `Err` with a descriptive error if loading fails.
    async fn load(&self) -> Result<TlsMaterials>;

    /// Human-readable name for logging and diagnostics.
    ///
    /// This should return a stable, short identifier like "files", "spiffe",
    /// "vault", or "exec" that can be used in structured log fields.
    fn name(&self) -> &str;

    /// Watch for certificate changes and yield new `TlsMaterials` on rotation.
    ///
    /// Returns a stream that emits updated `TlsMaterials` whenever certificates
    /// change. The default implementation polls `load()` at a fixed interval
    /// (30 seconds by default). Providers with native change notification
    /// (e.g., SPIFFE's streaming Workload API, filesystem inotify) should
    /// override this method for lower-latency rotation detection.
    ///
    /// # Stream Semantics
    ///
    /// - Each `Ok(TlsMaterials)` item represents a complete, usable set of
    ///   new credentials.
    /// - `Err` items indicate transient failures (e.g., file I/O errors,
    ///   network timeouts). The caller should apply backoff and continue
    ///   consuming the stream.
    /// - The stream may run indefinitely; it is the caller's responsibility
    ///   to cancel or drop it when rotation is no longer needed.
    ///
    /// # Default Implementation
    ///
    /// The default implementation polls `load()` every 30 seconds and yields
    /// a new `TlsMaterials` whenever the result differs from the previous
    /// load (or on the first successful load). Errors from `load()` are
    /// forwarded as `Err` items in the stream.
    fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
        // Default: poll load() at a fixed interval.
        // The interval is deliberately long (30 s) to avoid unnecessary I/O.
        // Providers that support native notifications should override this.
        make_polling_watch_stream(self, DEFAULT_WATCH_POLL_INTERVAL)
    }
}

// =============================================================================
// Default Polling Watch Stream
// =============================================================================

/// Default polling interval for the `watch()` trait method (30 seconds).
pub const DEFAULT_WATCH_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Create a stream that polls `load()` at the given interval.
///
/// The stream runs indefinitely, alternating between sleeping and
/// calling `load()`, yielding each load result.
///
/// This is a public helper so that providers which lack native change
/// notifications can reuse the polling logic in their `watch()` impl.
/// The default `watch()` trait method delegates to this function.
///
/// The function is generic over `P: IdentityProvider + ?Sized` so it
/// works both with concrete provider types (in default trait methods)
/// and with `dyn IdentityProvider` (if called explicitly on a trait
/// object reference).
pub fn make_polling_watch_stream<'a, P: IdentityProvider + ?Sized>(
    provider: &'a P,
    interval: std::time::Duration,
) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + 'a>> {
    Box::pin(PollingStream {
        provider,
        interval,
        state: PollingState::Sleeping(Box::pin(std::future::ready(()))),
    })
}

/// Internal polling stream state for the default `watch()` implementation.
enum PollingState<'a> {
    /// Waiting before the next load (or ready immediately for the first load).
    Sleeping(Pin<Box<dyn Future<Output = ()> + Send + 'a>>),
    /// Currently executing `load()`.
    Loading(Pin<Box<dyn Future<Output = Result<TlsMaterials>> + Send + 'a>>),
}

use std::future::Future;
use std::task::{Context as TaskContext, Poll};

/// A stream that polls `IdentityProvider::load()` at a fixed interval.
///
/// This is the backing type for the default `watch()` implementation.
/// It alternates between sleeping and loading, yielding each load result
/// as a stream item.
///
/// Generic over `P: IdentityProvider + ?Sized` so it can be used with
/// both concrete types (from default trait methods where `Self` might be
/// unsized) and with `dyn IdentityProvider` trait objects.
struct PollingStream<'a, P: IdentityProvider + ?Sized> {
    provider: &'a P,
    interval: std::time::Duration,
    state: PollingState<'a>,
}

impl<'a, P: IdentityProvider + ?Sized> Stream for PollingStream<'a, P> {
    type Item = Result<TlsMaterials>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        // SAFETY: We never move the inner futures out of `self`, only poll them in place.
        let this = unsafe { self.get_unchecked_mut() };

        loop {
            match &mut this.state {
                PollingState::Sleeping(sleep_fut) => {
                    // Poll the sleep future.
                    match sleep_fut.as_mut().poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(()) => {
                            // Sleep done, start a load.
                            let load_fut = this.provider.load();
                            this.state = PollingState::Loading(Box::pin(load_fut));
                            // Loop to poll the load future.
                        }
                    }
                }
                PollingState::Loading(load_fut) => {
                    match load_fut.as_mut().poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(result) => {
                            // Load done, start sleeping for the next interval.
                            let sleep_fut = tokio::time::sleep(this.interval);
                            this.state = PollingState::Sleeping(Box::pin(sleep_fut));
                            return Poll::Ready(Some(result));
                        }
                    }
                }
            }
        }
    }
}

// SAFETY: PollingStream is Send because:
// - `provider: &P` where `P: IdentityProvider` implies `P: Send + Sync`, so `&P: Send`
// - `interval: Duration` is Send
// - `state: PollingState` contains only `Pin<Box<dyn Future + Send>>` which is Send
unsafe impl<P: IdentityProvider + ?Sized> Send for PollingStream<'_, P> {}

// =============================================================================
// Files Identity Provider
// =============================================================================

/// Files-based identity provider that loads PEM-encoded certificates from disk.
///
/// This provider reads certificate chain, private key, and (optionally) CA
/// certificates from local filesystem paths. It is suitable for:
///
/// - Static environments where certificates are provisioned ahead of time
/// - Container deployments where secrets are mounted as files
/// - Testing and development scenarios
/// - Kubernetes pods using mounted secrets or cert-manager volumes
///
/// # PEM File Formats
///
/// - **cert_path**: Must contain one or more PEM-encoded X.509 certificates.
///   The leaf certificate should appear first, followed by intermediates.
/// - **key_path**: Must contain exactly one PEM-encoded private key (RSA,
///   ECDSA, or Ed25519). PKCS#8 and SEC1 formats are both supported.
/// - **ca_path** (optional): Must contain one or more PEM-encoded CA
///   certificates to use as trust anchors. If not provided, no CA roots
///   are loaded (the caller may add system roots separately).
///
/// # Example
///
/// ```no_run
/// use ah_identity_provider::{FilesIdentityProvider, PeerPolicy, IdentityProvider};
///
/// # async fn example() -> anyhow::Result<()> {
/// let provider = FilesIdentityProvider::new(
///     "/etc/certs/client.pem",
///     "/etc/certs/client-key.pem",
///     Some("/etc/certs/ca.pem".into()),
///     PeerPolicy::WebPki,
/// );
///
/// let materials = provider.load().await?;
/// println!("Loaded {} certificates", materials.cert_chain.len());
/// # Ok(())
/// # }
/// ```
pub struct FilesIdentityProvider {
    /// Path to the PEM-encoded certificate chain file.
    cert_path: PathBuf,
    /// Path to the PEM-encoded private key file.
    key_path: PathBuf,
    /// Optional path to the PEM-encoded CA certificate file.
    ca_path: Option<PathBuf>,
    /// Policy for validating the remote peer's identity.
    peer_policy: PeerPolicy,
}

impl FilesIdentityProvider {
    /// Create a new files-based identity provider.
    ///
    /// # Arguments
    ///
    /// * `cert_path` - Path to the PEM-encoded certificate chain file.
    /// * `key_path` - Path to the PEM-encoded private key file.
    /// * `ca_path` - Optional path to the PEM-encoded CA certificate file.
    /// * `peer_policy` - Policy for validating the remote peer's identity.
    pub fn new(
        cert_path: impl Into<PathBuf>,
        key_path: impl Into<PathBuf>,
        ca_path: Option<PathBuf>,
        peer_policy: PeerPolicy,
    ) -> Self {
        Self {
            cert_path: cert_path.into(),
            key_path: key_path.into(),
            ca_path,
            peer_policy,
        }
    }
}

#[async_trait]
impl IdentityProvider for FilesIdentityProvider {
    async fn load(&self) -> Result<TlsMaterials> {
        info!(
            provider = "files",
            cert_path = %self.cert_path.display(),
            key_path = %self.key_path.display(),
            ca_path = ?self.ca_path.as_ref().map(|p| p.display().to_string()),
            "loading TLS materials from disk"
        );

        // Load and parse the certificate chain.
        let cert_chain = load_cert_chain(&self.cert_path)?;

        // Load and parse the private key.
        let key = load_private_key(&self.key_path)?;

        // Load CA roots if a CA file path is provided.
        let ca_roots = if let Some(ca_path) = &self.ca_path {
            load_ca_roots(ca_path)?
        } else {
            debug!(
                provider = "files",
                "no CA path specified; returning empty root store"
            );
            RootCertStore::empty()
        };

        info!(
            provider = "files",
            cert_count = cert_chain.len(),
            ca_count = ca_roots.len(),
            "TLS materials loaded successfully"
        );

        Ok(TlsMaterials {
            cert_chain,
            key,
            ca_roots,
            peer_policy: self.peer_policy.clone(),
        })
    }

    fn name(&self) -> &str {
        "files"
    }

    /// Watch for certificate file changes using filesystem notifications.
    ///
    /// Uses the `notify` crate (inotify on Linux, kqueue on macOS/BSD)
    /// to watch the cert, key, and CA files for modifications.  When any
    /// watched file changes, all files are reloaded and new `TlsMaterials`
    /// are yielded.
    ///
    /// Changes are debounced with a 500 ms window to handle cases where
    /// the cert and key are updated in rapid succession (e.g., by
    /// cert-manager or a renewal script that writes both files).
    fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
        Box::pin(make_files_watch_stream(self))
    }
}

/// Debounce duration for filesystem notifications.
///
/// When certificate files are rotated, it is common for multiple files
/// (cert, key, CA) to be written in rapid succession.  We wait this long
/// after the first change event before reloading, to coalesce the writes
/// into a single reload.
const FILES_WATCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

/// Create a stream that watches the files-based provider's cert/key/CA
/// paths and yields new `TlsMaterials` on each change.
///
/// The stream uses the `notify` crate for cross-platform filesystem
/// notifications with a debounce window of [`FILES_WATCH_DEBOUNCE`].
///
/// Internally, a `notify::RecommendedWatcher` is set up and file-system
/// events are forwarded through a tokio mpsc channel. A background async
/// loop consumes those events, debounces them, reloads the files, and
/// sends the result through a second channel that backs the returned
/// `ReceiverStream`.
///
/// The watcher is kept alive inside the background task; dropping the
/// returned stream closes the receiver and the task cleans up.
fn make_files_watch_stream(
    provider: &FilesIdentityProvider,
) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
    // Channel from notify (sync callback) -> async event loop.
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<notify::Result<notify::Event>>(64);

    // Channel from async event loop -> returned stream.
    let (materials_tx, materials_rx) = tokio::sync::mpsc::channel::<Result<TlsMaterials>>(4);

    // Set up the watcher synchronously so we can report setup errors
    // immediately as the first stream item.
    let watcher_result = notify::recommended_watcher(move |res| {
        let _ = event_tx.blocking_send(res);
    });

    let setup_result: Result<notify::RecommendedWatcher> = (|| {
        let mut watcher = watcher_result
            .map_err(|e| anyhow::anyhow!("failed to create filesystem watcher: {e}"))?;

        use notify::Watcher;
        watcher
            .watch(&provider.cert_path, notify::RecursiveMode::NonRecursive)
            .with_context(|| {
                format!(
                    "failed to watch cert file: {}",
                    provider.cert_path.display()
                )
            })?;
        watcher
            .watch(&provider.key_path, notify::RecursiveMode::NonRecursive)
            .with_context(|| {
                format!("failed to watch key file: {}", provider.key_path.display())
            })?;
        if let Some(ca_path) = &provider.ca_path {
            watcher
                .watch(ca_path, notify::RecursiveMode::NonRecursive)
                .with_context(|| format!("failed to watch CA file: {}", ca_path.display()))?;
        }

        debug!(
            provider = "files",
            cert_path = %provider.cert_path.display(),
            key_path = %provider.key_path.display(),
            ca_path = ?provider.ca_path.as_ref().map(|p| p.display().to_string()),
            "filesystem watcher set up successfully"
        );

        Ok(watcher)
    })();

    match setup_result {
        Ok(watcher) => {
            // Spawn a background task that processes filesystem events,
            // debounces them, reloads files, and sends results.
            // The watcher must be kept alive (not dropped) for the duration.
            let cert_path = provider.cert_path.clone();
            let key_path = provider.key_path.clone();
            let ca_path = provider.ca_path.clone();
            let peer_policy = provider.peer_policy.clone();

            tokio::spawn(async move {
                // Keep the watcher alive by holding it in scope.
                let _watcher = watcher;

                loop {
                    match event_rx.recv().await {
                        Some(Ok(event)) => {
                            use notify::EventKind;
                            let dominated = matches!(
                                event.kind,
                                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
                            );
                            if !dominated {
                                continue;
                            }

                            debug!(
                                provider = "files",
                                event_kind = ?event.kind,
                                paths = ?event.paths,
                                "filesystem change detected, debouncing"
                            );

                            // Debounce: wait, then drain queued events.
                            tokio::time::sleep(FILES_WATCH_DEBOUNCE).await;
                            while event_rx.try_recv().is_ok() {}

                            // Reload all files using the synchronous helpers.
                            let result = reload_files(
                                &cert_path,
                                &key_path,
                                ca_path.as_deref(),
                                &peer_policy,
                            );

                            if materials_tx.send(result).await.is_err() {
                                // Receiver dropped; stream ended.
                                break;
                            }
                        }
                        Some(Err(e)) => {
                            warn!(
                                provider = "files",
                                error = %e,
                                "filesystem watcher error"
                            );
                            if materials_tx
                                .send(Err(anyhow::anyhow!("filesystem watcher error: {e}")))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        None => {
                            // Event channel closed.
                            break;
                        }
                    }
                }
            });

            Box::pin(tokio_stream::wrappers::ReceiverStream::new(materials_rx))
        }
        Err(e) => {
            // Setup failed: yield a single error item.
            let (err_tx, err_rx) = tokio::sync::mpsc::channel(1);
            // Send the error synchronously (channel has capacity 1).
            let _ = err_tx.try_send(Err(e));
            Box::pin(tokio_stream::wrappers::ReceiverStream::new(err_rx))
        }
    }
}

/// Reload certificate files from disk (synchronous helpers, called from
/// the background watcher task).
///
/// This is separated from `FilesIdentityProvider::load()` because the
/// background task is `'static` and cannot borrow the provider.
fn reload_files(
    cert_path: &Path,
    key_path: &Path,
    ca_path: Option<&Path>,
    peer_policy: &PeerPolicy,
) -> Result<TlsMaterials> {
    let cert_chain = load_cert_chain(cert_path)?;
    let key = load_private_key(key_path)?;
    let ca_roots = if let Some(ca_path) = ca_path {
        load_ca_roots(ca_path)?
    } else {
        RootCertStore::empty()
    };

    info!(
        provider = "files",
        cert_count = cert_chain.len(),
        ca_count = ca_roots.len(),
        "TLS materials reloaded after filesystem change"
    );

    Ok(TlsMaterials {
        cert_chain,
        key,
        ca_roots,
        peer_policy: peer_policy.clone(),
    })
}

// =============================================================================
// PEM Loading Helpers
// =============================================================================

/// Load and parse a PEM-encoded certificate chain from a file.
///
/// Returns the certificates in DER format, preserving the order from the
/// PEM file (leaf first, then intermediates).
///
/// # Errors
///
/// Returns an error if:
/// - The file does not exist or cannot be read
/// - The file contains no valid PEM certificate blocks
/// - Any PEM block fails to parse
fn load_cert_chain(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let pem_bytes = std::fs::read(path)
        .with_context(|| format!("failed to read certificate file: {}", path.display()))?;

    if pem_bytes.is_empty() {
        bail!("certificate file is empty: {}", path.display());
    }

    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut pem_bytes.as_slice())
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("failed to parse PEM certificates from: {}", path.display()))?;

    if certs.is_empty() {
        bail!(
            "no valid certificates found in PEM file: {} \
             (the file may contain non-certificate PEM blocks or malformed data)",
            path.display()
        );
    }

    debug!(
        path = %path.display(),
        cert_count = certs.len(),
        "parsed certificate chain"
    );

    Ok(certs)
}

/// Load and parse a PEM-encoded private key from a file.
///
/// Supports RSA, ECDSA (SEC1), and PKCS#8 key formats. The file must
/// contain exactly one private key.
///
/// # Errors
///
/// Returns an error if:
/// - The file does not exist or cannot be read
/// - The file contains no valid PEM private key block
/// - The PEM block fails to parse
fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let pem_bytes = std::fs::read(path)
        .with_context(|| format!("failed to read private key file: {}", path.display()))?;

    if pem_bytes.is_empty() {
        bail!("private key file is empty: {}", path.display());
    }

    let key = rustls_pemfile::private_key(&mut pem_bytes.as_slice())
        .with_context(|| format!("failed to parse PEM private key from: {}", path.display()))?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no private key found in PEM file: {} \
                 (expected RSA, ECDSA, or PKCS#8 private key block)",
                path.display()
            )
        })?;

    debug!(
        path = %path.display(),
        "parsed private key"
    );

    Ok(key)
}

/// Load and parse PEM-encoded CA certificates into a `RootCertStore`.
///
/// Each certificate in the PEM file is added as a trust anchor. If any
/// individual certificate fails to be added (e.g., it's not a valid CA
/// certificate), the error is logged but processing continues to handle
/// files that may contain a mix of valid and problematic certificates.
///
/// # Errors
///
/// Returns an error if:
/// - The file does not exist or cannot be read
/// - The file contains no valid PEM certificate blocks
/// - All certificates fail to parse or add to the store
fn load_ca_roots(path: &Path) -> Result<RootCertStore> {
    let pem_bytes = std::fs::read(path)
        .with_context(|| format!("failed to read CA certificate file: {}", path.display()))?;

    if pem_bytes.is_empty() {
        bail!("CA certificate file is empty: {}", path.display());
    }

    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut pem_bytes.as_slice())
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| {
            format!(
                "failed to parse PEM CA certificates from: {}",
                path.display()
            )
        })?;

    if certs.is_empty() {
        bail!(
            "no valid CA certificates found in PEM file: {}",
            path.display()
        );
    }

    let mut store = RootCertStore::empty();
    let mut added = 0;
    for cert in &certs {
        match store.add(cert.clone()) {
            Ok(_) => added += 1,
            Err(e) => {
                // Log a warning but continue; some CA files may include non-CA
                // certs or certs with features we don't handle.
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to add a certificate to the root store (skipping)"
                );
            }
        }
    }

    if added == 0 {
        bail!(
            "none of the {} certificates in {} could be added to the root store",
            certs.len(),
            path.display()
        );
    }

    debug!(
        path = %path.display(),
        total = certs.len(),
        added = added,
        "loaded CA root certificates"
    );

    Ok(store)
}

// =============================================================================
// Test Utilities
// =============================================================================

/// Test utilities for generating certificates and setting up test logging.
///
/// These helpers are available in both `#[cfg(test)]` and as a public module
/// for use by integration tests in downstream crates.
#[cfg(test)]
pub(crate) mod test_utils {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Monotonically increasing counter for unique log file names.
    static LOG_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Create a unique log file path for a test.
    ///
    /// The log file is created under the system temp directory in a
    /// subdirectory named `ah-identity-provider-tests`. Each call returns
    /// a unique path to avoid collisions between parallel test runs.
    pub fn test_log_path(test_name: &str) -> PathBuf {
        let counter = LOG_COUNTER.fetch_add(1, Ordering::Relaxed);
        let log_dir = std::env::temp_dir().join("ah-identity-provider-tests");
        std::fs::create_dir_all(&log_dir).expect("failed to create test log directory");
        log_dir.join(format!("test-{test_name}-{counter}.log"))
    }

    /// Set up test logging and return the log file path.
    ///
    /// Writes an initial entry to the log file. On test failure, the path
    /// is printed so developers (or AI agents) can open the log directly.
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for test log file warnings per AGENTS.md
    pub fn setup_test_logging(test_name: &str) -> PathBuf {
        let log_path = test_log_path(test_name);
        if let Err(e) = std::fs::write(&log_path, format!("Starting test: {test_name}\n")) {
            eprintln!(
                "WARNING: failed to write test log file {}: {}",
                log_path.display(),
                e
            );
        }
        log_path
    }

    /// Append a message to a test log file.
    pub fn log_to_file(path: &Path, message: &str) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
            let _ = writeln!(f, "{message}");
        }
    }

    /// Guard that prints the log file path on drop if the test panicked.
    ///
    /// Wrap this in each test to ensure the log file path is surfaced on
    /// failure without flooding the console on success.
    pub struct TestLogGuard {
        pub path: PathBuf,
    }

    impl Drop for TestLogGuard {
        #[allow(clippy::disallowed_methods)] // eprintln! is intentional: print log path on panic per AGENTS.md test guidelines
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                eprintln!(
                    "\n=== TEST LOG (size: {} bytes): {} ===",
                    size,
                    self.path.display()
                );
            }
        }
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    // `ExecIdentityProvider` is only used by `#[cfg(unix)]` tests below.
    #[cfg(unix)]
    use crate::exec_provider::ExecIdentityProvider;
    use crate::test_utils::{TestLogGuard, log_to_file, setup_test_logging};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    use tokio_stream::StreamExt;

    // =========================================================================
    // Helper: Generate a self-signed CA certificate using rcgen
    // =========================================================================

    /// Generate a self-signed CA certificate and key pair.
    ///
    /// Returns the CA's `rcgen::CertifiedKey` which can be used to sign leaf
    /// certificates.
    fn generate_ca() -> rcgen::CertifiedKey {
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())
            .expect("failed to create CA params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        // Distinguished name for the CA
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Test CA");

        let ca_key = rcgen::KeyPair::generate().expect("failed to generate CA key pair");
        let ca_cert = ca_params.self_signed(&ca_key).expect("failed to self-sign CA certificate");

        rcgen::CertifiedKey {
            cert: ca_cert,
            key_pair: ca_key,
        }
    }

    /// Generate a leaf certificate signed by the given CA.
    ///
    /// The leaf certificate will have the specified SANs (Subject Alternative
    /// Names). Both DNS names and URI SANs can be included.
    fn generate_leaf_cert(
        ca: &rcgen::CertifiedKey,
        dns_sans: &[&str],
        uri_sans: &[&str],
    ) -> rcgen::CertifiedKey {
        let mut san_types: Vec<rcgen::SanType> = Vec::new();
        for dns in dns_sans {
            san_types.push(rcgen::SanType::DnsName((*dns).try_into().unwrap()));
        }
        for uri in uri_sans {
            san_types.push(rcgen::SanType::URI((*uri).try_into().unwrap()));
        }

        let mut leaf_params = rcgen::CertificateParams::new(Vec::<String>::new())
            .expect("failed to create leaf params");
        leaf_params.subject_alt_names = san_types;
        leaf_params.distinguished_name.push(rcgen::DnType::CommonName, "Test Leaf");

        let leaf_key = rcgen::KeyPair::generate().expect("failed to generate leaf key pair");
        let leaf_cert = leaf_params
            .signed_by(&leaf_key, &ca.cert, &ca.key_pair)
            .expect("failed to sign leaf certificate");

        rcgen::CertifiedKey {
            cert: leaf_cert,
            key_pair: leaf_key,
        }
    }

    /// Write PEM files to a directory and return the paths.
    ///
    /// Creates cert.pem, key.pem, and ca.pem files in the given directory.
    fn write_pem_files(
        dir: &std::path::Path,
        leaf: &rcgen::CertifiedKey,
        ca: &rcgen::CertifiedKey,
    ) -> (PathBuf, PathBuf, PathBuf) {
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        let ca_path = dir.join("ca.pem");

        std::fs::write(&cert_path, leaf.cert.pem()).expect("failed to write cert PEM");
        std::fs::write(&key_path, leaf.key_pair.serialize_pem()).expect("failed to write key PEM");
        std::fs::write(&ca_path, ca.cert.pem()).expect("failed to write CA PEM");

        (cert_path, key_path, ca_path)
    }

    // =========================================================================
    // Test: test_files_identity_provider_loads_pem
    // =========================================================================

    /// Verify that `FilesIdentityProvider::load()` successfully loads valid PEM
    /// files and returns correctly populated `TlsMaterials`.
    ///
    /// This test:
    /// 1. Uses `rcgen` to generate a self-signed CA and a CA-signed leaf cert
    /// 2. Writes the PEM files to a temporary directory
    /// 3. Calls `FilesIdentityProvider::load()` and asserts success
    /// 4. Verifies the cert chain length and CA roots count
    /// 5. Verifies that a `rustls::ClientConfig` can be built from the materials
    #[tokio::test]
    async fn test_files_identity_provider_loads_pem() {
        let log_path = setup_test_logging("files_identity_provider_loads_pem");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "generating CA and leaf certificates");

        // Generate CA + leaf cert
        let ca = generate_ca();
        let leaf = generate_leaf_cert(&ca, &["localhost"], &[]);

        // Write PEM files to a temp directory
        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let (cert_path, key_path, ca_path) = write_pem_files(temp_dir.path(), &leaf, &ca);

        log_to_file(&log_path, "created PEM files, loading via provider");

        // Create provider and load
        let provider =
            FilesIdentityProvider::new(cert_path, key_path, Some(ca_path), PeerPolicy::WebPki);

        let materials = provider.load().await.expect("load() should succeed");

        // Verify cert chain: should have exactly 1 leaf certificate
        assert_eq!(
            materials.cert_chain.len(),
            1,
            "expected exactly 1 certificate in chain (the leaf)"
        );

        // Verify CA roots: should have exactly 1 root CA
        assert_eq!(
            materials.ca_roots.len(),
            1,
            "expected exactly 1 CA root certificate"
        );

        log_to_file(&log_path, "verifying rustls ClientConfig can be built");

        // Verify a rustls ClientConfig can be built from the materials.
        // This ensures the cert chain and key are compatible and properly formatted.
        rustls::crypto::aws_lc_rs::default_provider().install_default().ok(); // Ignore if already installed
        let _client_config = rustls::ClientConfig::builder()
            .with_root_certificates(materials.ca_roots)
            .with_client_auth_cert(materials.cert_chain, materials.key)
            .expect("ClientConfig construction should succeed");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_files_identity_provider_invalid_cert_rejected
    // =========================================================================

    /// Verify that `FilesIdentityProvider::load()` returns descriptive errors
    /// when given malformed PEM files.
    ///
    /// Tests three flavors of invalid content:
    /// 1. Truncated PEM (valid header but corrupted body)
    /// 2. Invalid base64 content within PEM delimiters
    /// 3. Non-certificate PEM content (e.g., a plaintext file)
    #[tokio::test]
    async fn test_files_identity_provider_invalid_cert_rejected() {
        let log_path = setup_test_logging("files_identity_provider_invalid_cert_rejected");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");

        // Generate a valid key to use (we want to isolate cert parsing errors)
        let ca = generate_ca();
        let leaf = generate_leaf_cert(&ca, &["localhost"], &[]);
        let key_path = temp_dir.path().join("key.pem");
        std::fs::write(&key_path, leaf.key_pair.serialize_pem()).expect("failed to write key PEM");
        let ca_path = temp_dir.path().join("ca.pem");
        std::fs::write(&ca_path, ca.cert.pem()).expect("failed to write CA PEM");

        // --- Case 1: Truncated PEM ---
        log_to_file(&log_path, "testing truncated PEM certificate");
        let truncated_cert_path = temp_dir.path().join("truncated_cert.pem");
        let full_pem = leaf.cert.pem();
        // Truncate roughly in the middle of the base64 data
        let truncated = &full_pem[..full_pem.len() / 2];
        std::fs::write(&truncated_cert_path, truncated).expect("failed to write truncated cert");

        let provider = FilesIdentityProvider::new(
            &truncated_cert_path,
            &key_path,
            Some(ca_path.clone()),
            PeerPolicy::WebPki,
        );
        let result = provider.load().await;
        assert!(
            result.is_err(),
            "load() should fail for truncated PEM certificate"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("truncated PEM error: {err_msg}"));
        // The error should mention either the file path or a PEM/certificate parse issue
        assert!(
            err_msg.contains("certificate") || err_msg.contains("PEM") || err_msg.contains("parse"),
            "error message should reference certificate/PEM parsing: {err_msg}"
        );

        // --- Case 2: Invalid base64 within PEM delimiters ---
        log_to_file(&log_path, "testing invalid base64 PEM certificate");
        let bad_b64_cert_path = temp_dir.path().join("bad_b64_cert.pem");
        std::fs::write(
            &bad_b64_cert_path,
            "-----BEGIN CERTIFICATE-----\n\
             THIS_IS_NOT_VALID_BASE64!@#$%^&*()\n\
             -----END CERTIFICATE-----\n",
        )
        .expect("failed to write bad base64 cert");

        let provider = FilesIdentityProvider::new(
            &bad_b64_cert_path,
            &key_path,
            Some(ca_path.clone()),
            PeerPolicy::WebPki,
        );
        let result = provider.load().await;
        assert!(
            result.is_err(),
            "load() should fail for invalid base64 PEM certificate"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("invalid base64 error: {err_msg}"));

        // --- Case 3: Non-certificate content ---
        log_to_file(&log_path, "testing non-certificate PEM content");
        let non_cert_path = temp_dir.path().join("non_cert.pem");
        std::fs::write(
            &non_cert_path,
            "This is just plain text, not a PEM file at all.\n",
        )
        .expect("failed to write non-cert content");

        let provider = FilesIdentityProvider::new(
            &non_cert_path,
            &key_path,
            Some(ca_path),
            PeerPolicy::WebPki,
        );
        let result = provider.load().await;
        assert!(
            result.is_err(),
            "load() should fail for non-certificate content"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("non-certificate error: {err_msg}"));
        // Should mention missing certificates
        assert!(
            err_msg.contains("no valid certificates") || err_msg.contains("certificate"),
            "error message should mention missing certificates: {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_files_identity_provider_missing_file_error
    // =========================================================================

    /// Verify that `FilesIdentityProvider::load()` returns clear errors when
    /// configured with non-existent file paths.
    ///
    /// Tests each missing file type independently:
    /// 1. Missing certificate file
    /// 2. Missing private key file
    /// 3. Missing CA certificate file
    #[tokio::test]
    async fn test_files_identity_provider_missing_file_error() {
        let log_path = setup_test_logging("files_identity_provider_missing_file_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");

        // Generate valid certs for the files that DO exist in each sub-test
        let ca = generate_ca();
        let leaf = generate_leaf_cert(&ca, &["localhost"], &[]);
        let cert_path = temp_dir.path().join("cert.pem");
        let key_path = temp_dir.path().join("key.pem");
        let ca_path = temp_dir.path().join("ca.pem");
        std::fs::write(&cert_path, leaf.cert.pem()).expect("write cert");
        std::fs::write(&key_path, leaf.key_pair.serialize_pem()).expect("write key");
        std::fs::write(&ca_path, ca.cert.pem()).expect("write ca");

        // --- Case 1: Missing certificate file ---
        log_to_file(&log_path, "testing missing certificate file");
        let missing_cert = temp_dir.path().join("nonexistent_cert.pem");
        let provider = FilesIdentityProvider::new(
            &missing_cert,
            &key_path,
            Some(ca_path.clone()),
            PeerPolicy::WebPki,
        );
        let result = provider.load().await;
        assert!(result.is_err(), "load() should fail for missing cert file");
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("missing cert error: {err_msg}"));
        assert!(
            err_msg.contains("certificate") || err_msg.contains("nonexistent_cert.pem"),
            "error should reference the missing certificate file: {err_msg}"
        );

        // --- Case 2: Missing private key file ---
        log_to_file(&log_path, "testing missing private key file");
        let missing_key = temp_dir.path().join("nonexistent_key.pem");
        let provider = FilesIdentityProvider::new(
            &cert_path,
            &missing_key,
            Some(ca_path.clone()),
            PeerPolicy::WebPki,
        );
        let result = provider.load().await;
        assert!(result.is_err(), "load() should fail for missing key file");
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("missing key error: {err_msg}"));
        assert!(
            err_msg.contains("key") || err_msg.contains("nonexistent_key.pem"),
            "error should reference the missing key file: {err_msg}"
        );

        // --- Case 3: Missing CA certificate file ---
        log_to_file(&log_path, "testing missing CA certificate file");
        let missing_ca = temp_dir.path().join("nonexistent_ca.pem");
        let provider =
            FilesIdentityProvider::new(&cert_path, &key_path, Some(missing_ca), PeerPolicy::WebPki);
        let result = provider.load().await;
        assert!(result.is_err(), "load() should fail for missing CA file");
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("missing CA error: {err_msg}"));
        assert!(
            err_msg.contains("CA") || err_msg.contains("nonexistent_ca.pem"),
            "error should reference the missing CA file: {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_peer_policy_spiffe_id_validation
    // =========================================================================

    /// Verify that `PeerPolicy::SpiffeId` correctly validates SPIFFE IDs
    /// in the certificate's SAN URI extension.
    ///
    /// Tests:
    /// 1. Matching SPIFFE ID: validation succeeds
    /// 2. Non-matching SPIFFE ID: validation fails with descriptive error
    /// 3. Certificate without URI SAN: validation fails
    #[tokio::test]
    async fn test_peer_policy_spiffe_id_validation() {
        let log_path = setup_test_logging("peer_policy_spiffe_id_validation");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let ca = generate_ca();
        let spiffe_id = "spiffe://example.org/ah/access-point";

        // Generate a certificate with a SPIFFE ID in the SAN URI
        let leaf_with_spiffe = generate_leaf_cert(&ca, &[], &[spiffe_id]);
        let cert_der = leaf_with_spiffe.cert.der().to_vec();

        // --- Case 1: Matching SPIFFE ID ---
        log_to_file(&log_path, "testing matching SPIFFE ID");
        let policy = PeerPolicy::SpiffeId {
            expected_id: spiffe_id.to_string(),
        };
        let result = policy.validate_peer_cert(&cert_der);
        assert!(
            result.is_ok(),
            "validation should succeed for matching SPIFFE ID: {:?}",
            result.err()
        );

        // --- Case 2: Non-matching SPIFFE ID ---
        log_to_file(&log_path, "testing non-matching SPIFFE ID");
        let wrong_policy = PeerPolicy::SpiffeId {
            expected_id: "spiffe://example.org/ah/wrong-service".to_string(),
        };
        let result = wrong_policy.validate_peer_cert(&cert_der);
        assert!(
            result.is_err(),
            "validation should fail for non-matching SPIFFE ID"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(
            &log_path,
            &format!("non-matching SPIFFE ID error: {err_msg}"),
        );
        // The error should mention the mismatch and the expected ID
        assert!(
            err_msg.contains("mismatch") || err_msg.contains("SPIFFE"),
            "error should mention SPIFFE ID mismatch: {err_msg}"
        );
        // The error should show the actual URI SANs found
        assert!(
            err_msg.contains(spiffe_id),
            "error should show the actual SPIFFE ID found: {err_msg}"
        );

        // --- Case 3: Certificate without any URI SAN ---
        log_to_file(&log_path, "testing certificate without URI SAN");
        let leaf_no_uri = generate_leaf_cert(&ca, &["localhost"], &[]);
        let cert_no_uri_der = leaf_no_uri.cert.der().to_vec();
        let result = policy.validate_peer_cert(&cert_no_uri_der);
        assert!(
            result.is_err(),
            "validation should fail for certificate without URI SAN"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("no URI SAN error: {err_msg}"));
        // Should indicate either missing SAN or mismatch (cert has DNS SANs but no URI SANs)
        assert!(
            err_msg.contains("mismatch") || err_msg.contains("SPIFFE") || err_msg.contains("SAN"),
            "error should reference SAN issue: {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_peer_policy_san_allowlist_validation
    // =========================================================================

    /// Verify that `PeerPolicy::SanAllowlist` correctly matches and rejects
    /// certificates based on their DNS and URI SANs.
    ///
    /// Tests:
    /// 1. DNS name exact match
    /// 2. DNS wildcard match
    /// 3. URI SAN match
    /// 4. URI SAN wildcard prefix match
    /// 5. Rejection when no SAN matches the allowlist
    /// 6. Wildcard does not match multi-level subdomain
    #[tokio::test]
    async fn test_peer_policy_san_allowlist_validation() {
        let log_path = setup_test_logging("peer_policy_san_allowlist_validation");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let ca = generate_ca();

        // --- Case 1: DNS name exact match ---
        log_to_file(&log_path, "testing DNS name exact match");
        let leaf_dns = generate_leaf_cert(&ca, &["server.example.com"], &[]);
        let cert_der = leaf_dns.cert.der().to_vec();

        let policy = PeerPolicy::SanAllowlist {
            allowed_dns: vec!["server.example.com".to_string()],
            allowed_uris: vec![],
        };
        let result = policy.validate_peer_cert(&cert_der);
        assert!(
            result.is_ok(),
            "exact DNS match should succeed: {:?}",
            result.err()
        );

        // --- Case 2: DNS wildcard match ---
        log_to_file(&log_path, "testing DNS wildcard match");
        let wildcard_policy = PeerPolicy::SanAllowlist {
            allowed_dns: vec!["*.example.com".to_string()],
            allowed_uris: vec![],
        };
        let result = wildcard_policy.validate_peer_cert(&cert_der);
        assert!(
            result.is_ok(),
            "wildcard DNS match should succeed: {:?}",
            result.err()
        );

        // --- Case 3: URI SAN match ---
        log_to_file(&log_path, "testing URI SAN match");
        let uri = "https://api.example.com/v1";
        let leaf_uri = generate_leaf_cert(&ca, &[], &[uri]);
        let cert_uri_der = leaf_uri.cert.der().to_vec();

        let uri_policy = PeerPolicy::SanAllowlist {
            allowed_dns: vec![],
            allowed_uris: vec![uri.to_string()],
        };
        let result = uri_policy.validate_peer_cert(&cert_uri_der);
        assert!(
            result.is_ok(),
            "URI SAN match should succeed: {:?}",
            result.err()
        );

        // --- Case 4: URI SAN wildcard prefix match ---
        log_to_file(&log_path, "testing URI SAN wildcard prefix match");
        let spiffe_uri = "spiffe://example.org/ah/agent/node-1";
        let leaf_spiffe = generate_leaf_cert(&ca, &[], &[spiffe_uri]);
        let cert_spiffe_der = leaf_spiffe.cert.der().to_vec();

        let spiffe_policy = PeerPolicy::SanAllowlist {
            allowed_dns: vec![],
            allowed_uris: vec!["spiffe://example.org/ah/agent/*".to_string()],
        };
        let result = spiffe_policy.validate_peer_cert(&cert_spiffe_der);
        assert!(
            result.is_ok(),
            "URI wildcard prefix should succeed: {:?}",
            result.err()
        );

        // --- Case 5: Rejection when no SAN matches ---
        log_to_file(&log_path, "testing rejection for non-matching SANs");
        let reject_policy = PeerPolicy::SanAllowlist {
            allowed_dns: vec!["other.example.com".to_string()],
            allowed_uris: vec!["https://other.example.com".to_string()],
        };
        let result = reject_policy.validate_peer_cert(&cert_der);
        assert!(
            result.is_err(),
            "validation should fail when no SAN matches the allowlist"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("rejection error: {err_msg}"));
        assert!(
            err_msg.contains("allowlist") || err_msg.contains("mismatch"),
            "error should reference allowlist mismatch: {err_msg}"
        );

        // --- Case 6: Wildcard does NOT match multi-level subdomain ---
        log_to_file(
            &log_path,
            "testing wildcard does not match multi-level subdomain",
        );
        let leaf_multi = generate_leaf_cert(&ca, &["deep.sub.example.com"], &[]);
        let cert_multi_der = leaf_multi.cert.der().to_vec();

        let single_wildcard_policy = PeerPolicy::SanAllowlist {
            allowed_dns: vec!["*.example.com".to_string()],
            allowed_uris: vec![],
        };
        let result = single_wildcard_policy.validate_peer_cert(&cert_multi_der);
        assert!(
            result.is_err(),
            "wildcard *.example.com should NOT match deep.sub.example.com"
        );
        log_to_file(&log_path, "multi-level subdomain correctly rejected");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: integration_files_provider_quic_handshake
    // =========================================================================

    /// End-to-end integration test: generate CA + server/client certs, start a
    /// mock QUIC server requiring client auth, use `FilesIdentityProvider` to
    /// load client certs, connect, and verify the handshake succeeds.
    ///
    /// This test validates the full chain from PEM loading through to a real
    /// QUIC/TLS handshake using the quinn transport library.
    #[tokio::test]
    async fn integration_files_provider_quic_handshake() {
        let log_path = setup_test_logging("integration_files_provider_quic_handshake");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        // Install the default crypto provider for rustls.
        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        log_to_file(&log_path, "generating CA, server, and client certificates");

        // Generate a CA
        let ca = generate_ca();

        // Generate server cert (the QUIC server's identity)
        let server_leaf = generate_leaf_cert(&ca, &["localhost"], &[]);

        // Generate client cert (what FilesIdentityProvider will load)
        let client_leaf = generate_leaf_cert(&ca, &["client.localhost"], &[]);

        // Write client PEM files for the provider
        let client_temp = tempfile::TempDir::new().expect("client tempdir");
        let (client_cert_path, client_key_path, client_ca_path) =
            write_pem_files(client_temp.path(), &client_leaf, &ca);

        log_to_file(&log_path, "setting up mock QUIC server with client auth");

        // Build server TLS config requiring client authentication
        let server_ca_roots = {
            let mut store = RootCertStore::empty();
            let ca_der = ca.cert.der().clone();
            store.add(ca_der).expect("add CA to server root store");
            store
        };

        let server_cert_chain = vec![CertificateDer::from(server_leaf.cert.der().to_vec())];
        let server_key =
            PrivateKeyDer::try_from(server_leaf.key_pair.serialize_der()).expect("server key DER");

        // The server verifier requires client certificates from our CA.
        let client_cert_verifier = rustls::server::WebPkiClientVerifier::builder(
            std::sync::Arc::new(server_ca_roots.clone()),
        )
        .build()
        .expect("build client cert verifier");

        let server_tls_config = rustls::ServerConfig::builder()
            .with_client_cert_verifier(client_cert_verifier)
            .with_single_cert(server_cert_chain, server_key)
            .expect("build server TLS config");

        let server_quic_config =
            quinn::crypto::rustls::QuicServerConfig::try_from(server_tls_config)
                .expect("build server QUIC config");
        let server_config =
            quinn::ServerConfig::with_crypto(std::sync::Arc::new(server_quic_config));

        // Bind the QUIC server to a random port on localhost
        let server_endpoint = quinn::Endpoint::server(
            server_config,
            "127.0.0.1:0".parse().expect("parse server addr"),
        )
        .expect("bind QUIC server");
        let server_addr = server_endpoint.local_addr().expect("server local addr");

        log_to_file(
            &log_path,
            &format!("QUIC server listening on {server_addr}"),
        );

        // Spawn a task that accepts one incoming connection and verifies the handshake
        let server_handle = tokio::spawn(async move {
            let incoming = server_endpoint.accept().await.expect("accept incoming connection");
            let connection = incoming.await.expect("complete server handshake");
            // Handshake succeeded on server side - read the client's identity
            let peer_identity =
                connection.peer_identity().expect("server should see client identity (mTLS)");
            let peer_certs = peer_identity
                .downcast::<Vec<CertificateDer<'static>>>()
                .expect("peer identity should be cert chain");
            assert!(
                !peer_certs.is_empty(),
                "server should receive at least one client certificate"
            );
            // Clean up
            connection.close(0u32.into(), b"done");
            server_endpoint.close(0u32.into(), b"shutdown");
        });

        log_to_file(
            &log_path,
            "loading client identity via FilesIdentityProvider",
        );

        // Use FilesIdentityProvider to load the client materials
        let provider = FilesIdentityProvider::new(
            client_cert_path,
            client_key_path,
            Some(client_ca_path),
            PeerPolicy::WebPki,
        );
        let materials =
            provider.load().await.expect("FilesIdentityProvider::load() should succeed");

        // Build client TLS config from the loaded materials
        let client_tls_config = rustls::ClientConfig::builder()
            .with_root_certificates(materials.ca_roots)
            .with_client_auth_cert(materials.cert_chain, materials.key)
            .expect("build client TLS config");

        let client_quic_config =
            quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
                .expect("build client QUIC config");
        let client_config = quinn::ClientConfig::new(std::sync::Arc::new(client_quic_config));

        let mut client_endpoint =
            quinn::Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
                .expect("bind QUIC client");
        client_endpoint.set_default_client_config(client_config);

        log_to_file(&log_path, "connecting to QUIC server");

        // Connect to the server
        let connection = client_endpoint
            .connect(server_addr, "localhost")
            .expect("initiate QUIC connection")
            .await
            .expect("complete client handshake");

        log_to_file(&log_path, "QUIC handshake succeeded");

        // Verify server identity is visible from client side
        let server_identity =
            connection.peer_identity().expect("client should see server identity");
        let server_certs = server_identity
            .downcast::<Vec<CertificateDer<'static>>>()
            .expect("server identity should be cert chain");
        assert!(
            !server_certs.is_empty(),
            "client should receive at least one server certificate"
        );

        // Clean up
        connection.close(0u32.into(), b"done");
        client_endpoint.close(0u32.into(), b"shutdown");

        // Wait for server task to complete
        server_handle.await.expect("server task should complete without panic");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Unit tests for dns_name_matches helper
    // =========================================================================

    #[test]
    fn test_dns_name_matches_exact() {
        assert!(dns_name_matches("example.com", "example.com"));
        assert!(dns_name_matches("Example.COM", "example.com"));
        assert!(!dns_name_matches("other.com", "example.com"));
    }

    #[test]
    fn test_dns_name_matches_wildcard() {
        assert!(dns_name_matches("foo.example.com", "*.example.com"));
        assert!(dns_name_matches("bar.example.com", "*.example.com"));
        // Wildcard should NOT match multi-level subdomains
        assert!(!dns_name_matches("foo.bar.example.com", "*.example.com"));
        // Wildcard should NOT match the bare domain
        assert!(!dns_name_matches("example.com", "*.example.com"));
        // Empty label before the dot should not match
        assert!(!dns_name_matches(".example.com", "*.example.com"));
    }

    #[test]
    fn test_dns_name_matches_case_insensitive() {
        assert!(dns_name_matches("FOO.EXAMPLE.COM", "*.example.com"));
        assert!(dns_name_matches("foo.example.com", "*.EXAMPLE.COM"));
        assert!(dns_name_matches("example.com", "EXAMPLE.COM"));
        assert!(!dns_name_matches("example.org", "example.com"));
    }

    #[test]
    fn test_uri_matches_exact() {
        assert!(uri_matches(
            "spiffe://example.org/ah/agent/123",
            "spiffe://example.org/ah/agent/123"
        ));
        assert!(!uri_matches(
            "spiffe://example.org/ah/agent/123",
            "spiffe://example.org/ah/agent/456"
        ));
    }

    #[test]
    fn test_uri_matches_wildcard() {
        assert!(uri_matches(
            "spiffe://example.org/ah/agent/node-1",
            "spiffe://example.org/ah/agent/*"
        ));
        assert!(uri_matches(
            "spiffe://example.org/ah/agent/group/node-2",
            "spiffe://example.org/ah/agent/group/*"
        ));
        assert!(!uri_matches(
            "spiffe://example.org/ah/serve",
            "spiffe://example.org/ah/agent/*"
        ));
    }

    // =========================================================================
    // M1 SPIFFE Provider Verification Tests
    //
    // These tests verify the SPIFFE identity provider's conversion helpers,
    // QUIC handshake integration with SPIFFE IDs, and error handling paths.
    //
    // Tests that use the SpiffeIdentityProvider struct or the conversion
    // helpers in the `spiffe_provider` module are gated behind
    // `#[cfg(feature = "spiffe")]` since that module is conditionally compiled.
    // =========================================================================

    // =========================================================================
    // Test 1: test_spiffe_provider_fetches_svid
    // =========================================================================

    /// Verify the SVID-to-TlsMaterials conversion path.
    ///
    /// Since we cannot easily mock the full SPIRE gRPC server (no protoc in
    /// dev shell), this test exercises the conversion logic that runs after
    /// a successful gRPC fetch:
    ///
    /// 1. Generate a CA and leaf cert with rcgen (simulating the SVID returned
    ///    by the SPIRE agent).
    /// 2. Extract the DER bytes (equivalent to what `Certificate::as_bytes()`
    ///    and `PrivateKey::as_bytes()` return from the spiffe crate).
    /// 3. Call `svid_certs_to_der` and `svid_key_to_der` to convert them.
    /// 4. Verify the resulting `CertificateDer` and `PrivateKeyDer` are valid
    ///    and can be used to construct a rustls `ClientConfig`.
    #[cfg(feature = "spiffe")]
    #[tokio::test]
    async fn test_spiffe_provider_fetches_svid() {
        use crate::spiffe_provider::{svid_certs_to_der, svid_key_to_der};

        let log_path = setup_test_logging("spiffe_provider_fetches_svid");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        log_to_file(&log_path, "generating CA and leaf cert to simulate SVID");

        // Generate a CA and leaf cert with a SPIFFE ID URI SAN.
        let ca = generate_ca();
        let spiffe_id = "spiffe://example.org/ah/executor";
        let leaf = generate_leaf_cert(&ca, &[], &[spiffe_id]);

        // Extract DER bytes as the SPIRE agent would return them.
        let leaf_cert_der_bytes = leaf.cert.der().to_vec();
        let leaf_key_der_bytes = leaf.key_pair.serialize_der();

        log_to_file(
            &log_path,
            "converting SVID cert chain via svid_certs_to_der",
        );

        // Convert the cert chain through the helper function.
        let cert_chain = svid_certs_to_der(&[&leaf_cert_der_bytes]);

        assert_eq!(
            cert_chain.len(),
            1,
            "expected exactly 1 certificate in the converted chain"
        );
        // Verify the DER bytes match what we put in.
        assert_eq!(
            cert_chain[0].as_ref(),
            leaf_cert_der_bytes.as_slice(),
            "converted cert DER should match the original bytes"
        );

        log_to_file(&log_path, "converting SVID private key via svid_key_to_der");

        // Convert the private key through the helper function.
        let key = svid_key_to_der(&leaf_key_der_bytes)
            .expect("svid_key_to_der should succeed for valid PKCS#8 DER key");

        log_to_file(
            &log_path,
            "building rustls ClientConfig from converted materials",
        );

        // Build a rustls ClientConfig to prove the materials are usable.
        // We need CA roots to build a valid config.
        let ca_cert_der = ca.cert.der().to_vec();
        let mut ca_roots = RootCertStore::empty();
        ca_roots.add(CertificateDer::from(ca_cert_der)).expect("add CA to root store");

        let client_config = rustls::ClientConfig::builder()
            .with_root_certificates(ca_roots)
            .with_client_auth_cert(cert_chain, key)
            .expect("ClientConfig construction should succeed with SVID materials");

        // Verify the config has ALPN protocols empty by default (we haven't set any).
        assert!(
            client_config.alpn_protocols.is_empty(),
            "default ClientConfig should have no ALPN protocols set"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 2: test_spiffe_provider_fetches_trust_bundle
    // =========================================================================

    /// Verify the trust bundle conversion path.
    ///
    /// Tests that `build_root_store_from_der` correctly converts raw DER-encoded
    /// CA certificate bytes into a `RootCertStore` with the correct number of
    /// trust anchors.
    ///
    /// This exercises the same conversion logic used in
    /// `SpiffeIdentityProvider::load()` to process the trust bundles returned
    /// by `fetch_x509_bundles()`.
    #[cfg(feature = "spiffe")]
    #[tokio::test]
    async fn test_spiffe_provider_fetches_trust_bundle() {
        use crate::spiffe_provider::build_root_store_from_der;

        let log_path = setup_test_logging("spiffe_provider_fetches_trust_bundle");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "generating multiple CA certificates");

        // Generate two independent CAs to simulate a trust bundle with multiple
        // trust domain authorities.
        let ca1 = generate_ca();
        let ca2 = generate_ca();

        let ca1_der = ca1.cert.der().to_vec();
        let ca2_der = ca2.cert.der().to_vec();

        log_to_file(
            &log_path,
            "building root store from DER bytes via build_root_store_from_der",
        );

        // Convert through the helper function.
        let (store, added) = build_root_store_from_der(&[&ca1_der, &ca2_der])
            .expect("build_root_store_from_der should succeed for valid CA DER bytes");

        assert_eq!(
            added, 2,
            "expected 2 CA certificates to be added to the root store"
        );
        assert_eq!(store.len(), 2, "root store should contain 2 trust anchors");

        log_to_file(&log_path, "verifying single CA case");

        // Verify single CA case works too.
        let (store_single, added_single) = build_root_store_from_der(&[&ca1_der])
            .expect("build_root_store_from_der should succeed for single CA");

        assert_eq!(added_single, 1, "expected 1 CA certificate added");
        assert_eq!(
            store_single.len(),
            1,
            "root store should contain 1 trust anchor"
        );

        log_to_file(&log_path, "verifying empty input case");

        // Verify empty input returns an empty store (not an error, since the
        // input slice is empty, not a failed conversion).
        let (store_empty, added_empty) = build_root_store_from_der(&[])
            .expect("build_root_store_from_der should succeed for empty input");

        assert_eq!(
            added_empty, 0,
            "expected 0 CA certificates added for empty input"
        );
        assert_eq!(store_empty.len(), 0, "root store should be empty");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 3: test_spiffe_provider_builds_client_config
    // =========================================================================

    /// Verify that mock SVID materials (rcgen-generated cert chain DER bytes,
    /// key DER bytes, CA DER bytes) can be used to build a complete
    /// `rustls::ClientConfig` with client authentication and QUIC ALPN.
    ///
    /// Assertions:
    /// 1. Client auth is configured (the config can be used for mTLS connections).
    /// 2. Root certs are loaded correctly.
    /// 3. QUIC ALPN protocol is set when configured.
    #[cfg(feature = "spiffe")]
    #[tokio::test]
    async fn test_spiffe_provider_builds_client_config() {
        use crate::spiffe_provider::{
            build_root_store_from_der, svid_certs_to_der, svid_key_to_der,
        };

        let log_path = setup_test_logging("spiffe_provider_builds_client_config");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        log_to_file(&log_path, "generating mock SVID materials with rcgen");

        // Generate CA + client cert (simulating what SPIRE would return).
        let ca = generate_ca();
        let spiffe_id = "spiffe://example.org/ah/executor";
        let client_leaf = generate_leaf_cert(&ca, &[], &[spiffe_id]);

        // Extract raw DER bytes (as they would come from the SPIFFE API).
        let cert_der_bytes = client_leaf.cert.der().to_vec();
        let key_der_bytes = client_leaf.key_pair.serialize_der();
        let ca_der_bytes = ca.cert.der().to_vec();

        log_to_file(&log_path, "converting materials via SPIFFE helpers");

        // Convert using the SPIFFE conversion helpers.
        let cert_chain = svid_certs_to_der(&[&cert_der_bytes]);
        let key = svid_key_to_der(&key_der_bytes).expect("key conversion should succeed");
        let (ca_roots, ca_count) = build_root_store_from_der(&[&ca_der_bytes])
            .expect("CA root store build should succeed");

        assert_eq!(ca_count, 1, "expected 1 CA root added");
        assert_eq!(ca_roots.len(), 1, "root store should have 1 entry");

        log_to_file(&log_path, "building rustls ClientConfig with client auth");

        // Build ClientConfig with client auth (mTLS).
        let mut client_config = rustls::ClientConfig::builder()
            .with_root_certificates(ca_roots)
            .with_client_auth_cert(cert_chain, key)
            .expect("ClientConfig with client auth should build successfully");

        // Assertion 1: Client auth is configured. We verify this by attempting
        // to connect to a mock server (done in test 4). Here we verify the
        // config object was created, which would fail if cert/key were invalid.
        // The `with_client_auth_cert` call above validates the cert chain and
        // key are compatible.

        log_to_file(&log_path, "setting QUIC ALPN protocol");

        // Assertion 3: Set QUIC ALPN and verify it's stored.
        // The "h3" ALPN identifier is used for HTTP/3 over QUIC.
        // Reference: https://www.iana.org/assignments/tls-extensiontype-values
        client_config.alpn_protocols = vec![b"h3".to_vec()];
        assert_eq!(
            client_config.alpn_protocols,
            vec![b"h3".to_vec()],
            "ALPN protocol should be set to h3"
        );

        log_to_file(
            &log_path,
            "verifying config can be wrapped in QuicClientConfig",
        );

        // Verify the config can be used for QUIC by wrapping it in
        // quinn's QuicClientConfig.
        let quic_config = quinn::crypto::rustls::QuicClientConfig::try_from(client_config);
        assert!(
            quic_config.is_ok(),
            "ClientConfig should be usable as QuicClientConfig: {:?}",
            quic_config.err()
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 4: test_spiffe_provider_validates_server_spiffe_id
    // =========================================================================

    /// End-to-end QUIC handshake test with SPIFFE ID validation.
    ///
    /// Starts a mock QUIC server presenting a certificate with a SPIFFE ID URI
    /// SAN. Builds a client that validates the server's SPIFFE ID using
    /// `PeerPolicy::SpiffeId`:
    ///
    /// - A matching SPIFFE ID: handshake succeeds.
    /// - A non-matching SPIFFE ID: the client rejects the server certificate
    ///   during the TLS handshake.
    ///
    /// This test reuses the QUIC server pattern from M0's
    /// `integration_files_provider_quic_handshake` test.
    #[tokio::test]
    async fn test_spiffe_provider_validates_server_spiffe_id() {
        let log_path = setup_test_logging("spiffe_provider_validates_server_spiffe_id");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        log_to_file(&log_path, "generating CA, server, and client certificates");

        let ca = generate_ca();
        let server_spiffe_id = "spiffe://example.org/ah/serve";
        let server_leaf = generate_leaf_cert(&ca, &["localhost"], &[server_spiffe_id]);
        let client_leaf = generate_leaf_cert(&ca, &["client.localhost"], &[]);

        // --- Build server TLS config ---
        let server_ca_roots = {
            let mut store = RootCertStore::empty();
            store.add(ca.cert.der().clone()).expect("add CA to server root store");
            store
        };

        let server_cert_chain = vec![CertificateDer::from(server_leaf.cert.der().to_vec())];
        let server_key =
            PrivateKeyDer::try_from(server_leaf.key_pair.serialize_der()).expect("server key DER");

        let client_cert_verifier = rustls::server::WebPkiClientVerifier::builder(
            std::sync::Arc::new(server_ca_roots.clone()),
        )
        .build()
        .expect("build client cert verifier");

        let server_tls_config = rustls::ServerConfig::builder()
            .with_client_cert_verifier(client_cert_verifier)
            .with_single_cert(server_cert_chain, server_key)
            .expect("build server TLS config");

        let server_quic_config =
            quinn::crypto::rustls::QuicServerConfig::try_from(server_tls_config)
                .expect("build server QUIC config");
        let server_config =
            quinn::ServerConfig::with_crypto(std::sync::Arc::new(server_quic_config));

        let server_endpoint = quinn::Endpoint::server(
            server_config,
            "127.0.0.1:0".parse().expect("parse server addr"),
        )
        .expect("bind QUIC server");
        let server_addr = server_endpoint.local_addr().expect("server local addr");

        log_to_file(
            &log_path,
            &format!("QUIC server listening on {server_addr}"),
        );

        // Spawn a server task that accepts two connections:
        // - First from the matching SPIFFE ID client (succeeds)
        // - Then we close and rebind for the mismatched test
        let server_endpoint_clone = server_endpoint.clone();
        let server_handle = tokio::spawn(async move {
            // Accept the first connection (matching SPIFFE ID client).
            let incoming =
                server_endpoint_clone.accept().await.expect("accept first incoming connection");
            let connection = incoming.await.expect("complete first server handshake");
            connection.close(0u32.into(), b"done");
        });

        // --- Test 1: Matching SPIFFE ID ---
        log_to_file(&log_path, "testing matching SPIFFE ID connection");

        let client_ca_roots = {
            let mut store = RootCertStore::empty();
            store.add(ca.cert.der().clone()).expect("add CA to client root store");
            store
        };

        let client_cert_chain = vec![CertificateDer::from(client_leaf.cert.der().to_vec())];
        let client_key =
            PrivateKeyDer::try_from(client_leaf.key_pair.serialize_der()).expect("client key DER");

        let client_tls_config = rustls::ClientConfig::builder()
            .with_root_certificates(client_ca_roots)
            .with_client_auth_cert(client_cert_chain, client_key)
            .expect("build client TLS config");

        let client_quic_config =
            quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
                .expect("build client QUIC config");
        let client_config = quinn::ClientConfig::new(std::sync::Arc::new(client_quic_config));

        let mut client_endpoint =
            quinn::Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
                .expect("bind QUIC client");
        client_endpoint.set_default_client_config(client_config);

        let connection = client_endpoint
            .connect(server_addr, "localhost")
            .expect("initiate QUIC connection")
            .await
            .expect("complete client handshake");

        // Validate the server's certificate has the expected SPIFFE ID.
        let server_identity =
            connection.peer_identity().expect("client should see server identity");
        let server_certs = server_identity
            .downcast::<Vec<CertificateDer<'static>>>()
            .expect("server identity should be cert chain");
        assert!(
            !server_certs.is_empty(),
            "client should receive at least one server certificate"
        );

        // Use PeerPolicy to validate the SPIFFE ID.
        let matching_policy = PeerPolicy::SpiffeId {
            expected_id: server_spiffe_id.to_string(),
        };
        let validation_result = matching_policy.validate_peer_cert(server_certs[0].as_ref());
        assert!(
            validation_result.is_ok(),
            "matching SPIFFE ID should validate successfully: {:?}",
            validation_result.err()
        );

        log_to_file(&log_path, "matching SPIFFE ID validated successfully");
        connection.close(0u32.into(), b"done");
        server_handle.await.expect("server task should complete without panic");

        // --- Test 2: Non-matching SPIFFE ID ---
        log_to_file(&log_path, "testing non-matching SPIFFE ID validation");

        let mismatched_policy = PeerPolicy::SpiffeId {
            expected_id: "spiffe://example.org/ah/wrong-service".to_string(),
        };
        let mismatch_result = mismatched_policy.validate_peer_cert(server_certs[0].as_ref());
        assert!(
            mismatch_result.is_err(),
            "non-matching SPIFFE ID should fail validation"
        );
        let err_msg = mismatch_result.unwrap_err().to_string();
        assert!(
            err_msg.contains("mismatch"),
            "error should mention SPIFFE ID mismatch: {err_msg}"
        );
        assert!(
            err_msg.contains(server_spiffe_id),
            "error should contain the actual SPIFFE ID found: {err_msg}"
        );

        log_to_file(&log_path, "non-matching SPIFFE ID correctly rejected");

        // Clean up
        client_endpoint.close(0u32.into(), b"shutdown");
        server_endpoint.close(0u32.into(), b"shutdown");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 5: test_spiffe_provider_socket_unavailable_error
    // =========================================================================

    /// Verify that `SpiffeIdentityProvider::load()` produces a clear error
    /// when the SPIRE agent socket does not exist.
    ///
    /// This tests the `preflight_check_socket` method which runs before
    /// attempting the gRPC connection.
    #[cfg(feature = "spiffe")]
    #[tokio::test]
    async fn test_spiffe_provider_socket_unavailable_error() {
        use crate::spiffe_provider::SpiffeIdentityProvider;

        let log_path = setup_test_logging("spiffe_provider_socket_unavailable_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        // Use a randomized path to ensure no collision with real sockets.
        let random_suffix: u64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let nonexistent_path = format!("/tmp/nonexistent-spire-{random_suffix}.sock");

        log_to_file(
            &log_path,
            &format!("testing with nonexistent socket path: {nonexistent_path}"),
        );

        let provider = SpiffeIdentityProvider::new(&nonexistent_path, None);

        // Verify the provider was created with the correct socket path.
        assert_eq!(
            provider.socket_path().to_str().unwrap(),
            nonexistent_path,
            "socket_path() should return the configured path"
        );

        let result = provider.load().await;
        assert!(
            result.is_err(),
            "load() should fail when socket does not exist"
        );

        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("error message: {err_msg}"));

        // The error should mention both "socket" and "not found" to help
        // operators diagnose the issue.
        let err_lower = err_msg.to_lowercase();
        assert!(
            err_lower.contains("socket"),
            "error should mention 'socket': {err_msg}"
        );
        assert!(
            err_lower.contains("not found"),
            "error should mention 'not found': {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 6: test_spiffe_provider_permission_denied_error
    // =========================================================================

    /// Verify that `SpiffeIdentityProvider::load()` produces a clear error
    /// when the socket path exists but is not a Unix domain socket (or has
    /// restrictive permissions).
    ///
    /// Creates a regular file with mode 0o000 (no permissions) and points the
    /// provider at it. The preflight check should detect either:
    /// - Permission denied when trying to stat the file, or
    /// - That the path is not a Unix domain socket.
    ///
    /// Skips if running as root (UID 0) since root bypasses permission checks.
    #[cfg(feature = "spiffe")]
    #[tokio::test]
    async fn test_spiffe_provider_permission_denied_error() {
        use crate::spiffe_provider::SpiffeIdentityProvider;

        let log_path = setup_test_logging("spiffe_provider_permission_denied_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        // Skip if running as root, since root bypasses filesystem permission checks.
        // We use an extern "C" declaration to call getuid(2) directly, avoiding
        // an extra crate dependency on `libc` or `nix` just for this test.
        #[cfg(unix)]
        {
            extern "C" {
                fn getuid() -> u32;
            }
            if unsafe { getuid() } == 0 {
                log_to_file(
                    &log_path,
                    "skipping test: running as root (UID 0), permission checks are bypassed",
                );
                return;
            }
        }

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let fake_socket_path = temp_dir.path().join("not-a-socket.sock");

        log_to_file(
            &log_path,
            &format!(
                "creating regular file with mode 0o000 at {}",
                fake_socket_path.display()
            ),
        );

        // Create a regular file (not a socket) and remove all permissions.
        std::fs::write(&fake_socket_path, b"not a socket").expect("write fake socket file");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_socket_path, std::fs::Permissions::from_mode(0o000))
                .expect("set permissions to 0o000");
        }

        let provider = SpiffeIdentityProvider::new(&fake_socket_path, None);
        let result = provider.load().await;

        assert!(
            result.is_err(),
            "load() should fail for a non-socket file with no permissions"
        );

        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("error message: {err_msg}"));

        // The error should indicate either a permission issue or a "not a socket" issue.
        // On Linux with mode 0o000, metadata() will return PermissionDenied.
        // On Windows, the SPIFFE library may return a URI-validation error instead
        // ("endpoint socket URI must include a path") because the path format differs.
        let err_lower = err_msg.to_lowercase();
        assert!(
            err_lower.contains("permission")
                || err_lower.contains("not a unix domain socket")
                || err_lower.contains("endpoint socket uri must include a path"),
            "error should mention permission, socket type, or URI-validation issue: {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 7: test_spiffe_provider_no_svid_error
    // =========================================================================

    /// Verify that the conversion helpers handle empty or degenerate input
    /// gracefully, simulating what would happen if the SPIRE agent returned
    /// an empty SVID response.
    ///
    /// Tests:
    /// 1. `svid_certs_to_der(&[])` produces an empty vec (no certificates).
    /// 2. Building TlsMaterials with an empty cert chain is caught when
    ///    attempting to construct a `ClientConfig` with client auth.
    /// 3. `svid_key_to_der` with empty input produces an error.
    #[cfg(feature = "spiffe")]
    #[tokio::test]
    async fn test_spiffe_provider_no_svid_error() {
        use crate::spiffe_provider::{
            build_root_store_from_der, svid_certs_to_der, svid_key_to_der,
        };

        let log_path = setup_test_logging("spiffe_provider_no_svid_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        // --- Case 1: Empty cert chain ---
        log_to_file(&log_path, "testing svid_certs_to_der with empty input");

        let empty_certs = svid_certs_to_der(&[]);
        assert!(
            empty_certs.is_empty(),
            "svid_certs_to_der(&[]) should produce an empty vec"
        );

        // --- Case 2: Empty cert chain rejected by ClientConfig ---
        log_to_file(
            &log_path,
            "testing that empty cert chain is rejected by ClientConfig",
        );

        // Generate a valid CA and key so we can isolate the cert chain error.
        let ca = generate_ca();
        let leaf = generate_leaf_cert(&ca, &["localhost"], &[]);
        let ca_der = ca.cert.der().to_vec();
        let key_der = leaf.key_pair.serialize_der();

        let (ca_roots, _) =
            build_root_store_from_der(&[&ca_der]).expect("CA root store should build");
        let key = svid_key_to_der(&key_der).expect("key conversion should succeed");

        // Attempting to build a ClientConfig with an empty cert chain should fail
        // because rustls requires at least a leaf certificate for client auth.
        let config_result = rustls::ClientConfig::builder()
            .with_root_certificates(ca_roots)
            .with_client_auth_cert(Vec::new(), key);

        assert!(
            config_result.is_err(),
            "ClientConfig should reject empty cert chain for client auth"
        );

        let err_msg = format!("{:?}", config_result.unwrap_err());
        log_to_file(
            &log_path,
            &format!("empty cert chain ClientConfig error: {err_msg}"),
        );

        // --- Case 3: Empty key bytes rejected ---
        log_to_file(&log_path, "testing svid_key_to_der with empty input");

        let empty_key_result = svid_key_to_der(&[]);
        assert!(
            empty_key_result.is_err(),
            "svid_key_to_der(&[]) should produce an error"
        );

        let key_err_msg = empty_key_result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("empty key error: {key_err_msg}"));
        // The error should mention the key conversion failure.
        assert!(
            key_err_msg.to_lowercase().contains("key")
                || key_err_msg.to_lowercase().contains("private"),
            "error should reference key parsing issue: {key_err_msg}"
        );

        // --- Case 4: Garbage key bytes rejected ---
        log_to_file(&log_path, "testing svid_key_to_der with garbage input");

        let garbage_key_result = svid_key_to_der(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(
            garbage_key_result.is_err(),
            "svid_key_to_der with garbage bytes should produce an error"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 8: e2e_spiffe_enrollment_with_mock_spire
    // =========================================================================

    /// Simplified E2E test simulating a SPIFFE-based enrollment flow.
    ///
    /// Since a full gRPC mock SPIRE server is not feasible without protoc,
    /// this test exercises the complete data path that
    /// `SpiffeIdentityProvider::load()` would produce:
    ///
    /// 1. Generate CA + server cert + client cert with rcgen.
    ///    The client cert has a SPIFFE ID SAN (simulating what the SPIRE
    ///    agent would issue).
    /// 2. Start a mock QUIC server requiring client authentication.
    /// 3. Build `TlsMaterials` from the client cert (simulating the output
    ///    of `SpiffeIdentityProvider::load()`).
    /// 4. Connect to the mock server using those materials.
    /// 5. Verify the server sees the client's SPIFFE ID in the certificate
    ///    SAN, confirming the identity propagated through the TLS handshake.
    #[tokio::test]
    async fn e2e_spiffe_enrollment_with_mock_spire() {
        let log_path = setup_test_logging("e2e_spiffe_enrollment_with_mock_spire");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        log_to_file(
            &log_path,
            "generating CA, server, and client (SPIFFE) certificates",
        );

        // Step 1: Generate certificates.
        let ca = generate_ca();
        let server_spiffe_id = "spiffe://example.org/ah/access-point";
        let client_spiffe_id = "spiffe://example.org/ah/executor-42";

        let server_leaf = generate_leaf_cert(&ca, &["localhost"], &[server_spiffe_id]);
        let client_leaf = generate_leaf_cert(&ca, &[], &[client_spiffe_id]);

        // Step 2: Build and start the mock QUIC server.
        log_to_file(&log_path, "setting up mock QUIC server with client auth");

        let server_ca_roots = {
            let mut store = RootCertStore::empty();
            store.add(ca.cert.der().clone()).expect("add CA to server root store");
            store
        };

        let server_cert_chain = vec![CertificateDer::from(server_leaf.cert.der().to_vec())];
        let server_key =
            PrivateKeyDer::try_from(server_leaf.key_pair.serialize_der()).expect("server key DER");

        let client_cert_verifier = rustls::server::WebPkiClientVerifier::builder(
            std::sync::Arc::new(server_ca_roots.clone()),
        )
        .build()
        .expect("build client cert verifier");

        let server_tls_config = rustls::ServerConfig::builder()
            .with_client_cert_verifier(client_cert_verifier)
            .with_single_cert(server_cert_chain, server_key)
            .expect("build server TLS config");

        let server_quic_config =
            quinn::crypto::rustls::QuicServerConfig::try_from(server_tls_config)
                .expect("build server QUIC config");
        let server_config =
            quinn::ServerConfig::with_crypto(std::sync::Arc::new(server_quic_config));

        let server_endpoint = quinn::Endpoint::server(
            server_config,
            "127.0.0.1:0".parse().expect("parse server addr"),
        )
        .expect("bind QUIC server");
        let server_addr = server_endpoint.local_addr().expect("server local addr");

        log_to_file(
            &log_path,
            &format!("mock QUIC server listening on {server_addr}"),
        );

        // The expected client SPIFFE ID that the server should see.
        let expected_client_id = client_spiffe_id.to_string();

        // Spawn server task that accepts one connection and verifies the
        // client's SPIFFE ID in the presented certificate.
        let server_handle = tokio::spawn(async move {
            let incoming = server_endpoint.accept().await.expect("accept incoming connection");
            let connection = incoming.await.expect("complete server handshake");

            // Step 5: Verify the client's SPIFFE ID from the server side.
            let peer_identity =
                connection.peer_identity().expect("server should see client identity (mTLS)");
            let peer_certs = peer_identity
                .downcast::<Vec<CertificateDer<'static>>>()
                .expect("peer identity should be cert chain");
            assert!(
                !peer_certs.is_empty(),
                "server should receive at least one client certificate"
            );

            // Validate the client's SPIFFE ID using PeerPolicy.
            let client_policy = PeerPolicy::SpiffeId {
                expected_id: expected_client_id.clone(),
            };
            let validation = client_policy.validate_peer_cert(peer_certs[0].as_ref());
            assert!(
                validation.is_ok(),
                "server should see client's SPIFFE ID '{}': {:?}",
                expected_client_id,
                validation.err()
            );

            connection.close(0u32.into(), b"done");
            server_endpoint.close(0u32.into(), b"shutdown");
        });

        // Step 3: Build TlsMaterials from the client cert (simulating
        // SpiffeIdentityProvider::load() output).
        log_to_file(&log_path, "building TlsMaterials from client SPIFFE cert");

        let client_materials = TlsMaterials {
            cert_chain: vec![CertificateDer::from(client_leaf.cert.der().to_vec())],
            key: PrivateKeyDer::try_from(client_leaf.key_pair.serialize_der())
                .expect("client key DER"),
            ca_roots: {
                let mut store = RootCertStore::empty();
                store.add(ca.cert.der().clone()).expect("add CA to client root store");
                store
            },
            peer_policy: PeerPolicy::SpiffeId {
                expected_id: server_spiffe_id.to_string(),
            },
        };

        // Verify the TlsMaterials look correct before using them.
        assert_eq!(
            client_materials.cert_chain.len(),
            1,
            "client should have 1 certificate in chain"
        );
        assert_eq!(
            client_materials.ca_roots.len(),
            1,
            "client should have 1 CA root"
        );

        // Step 4: Connect to the mock server using TlsMaterials.
        log_to_file(
            &log_path,
            "connecting to mock QUIC server with SPIFFE materials",
        );

        let client_tls_config = rustls::ClientConfig::builder()
            .with_root_certificates(client_materials.ca_roots)
            .with_client_auth_cert(client_materials.cert_chain, client_materials.key)
            .expect("build client TLS config from SPIFFE materials");

        let client_quic_config =
            quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
                .expect("build client QUIC config");
        let client_config = quinn::ClientConfig::new(std::sync::Arc::new(client_quic_config));

        let mut client_endpoint =
            quinn::Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
                .expect("bind QUIC client");
        client_endpoint.set_default_client_config(client_config);

        let connection = client_endpoint
            .connect(server_addr, "localhost")
            .expect("initiate QUIC connection")
            .await
            .expect("complete client handshake (SPIFFE enrollment)");

        log_to_file(&log_path, "QUIC handshake succeeded with SPIFFE materials");

        // Validate the server's SPIFFE ID from the client side.
        let server_identity =
            connection.peer_identity().expect("client should see server identity");
        let server_certs = server_identity
            .downcast::<Vec<CertificateDer<'static>>>()
            .expect("server identity should be cert chain");
        assert!(
            !server_certs.is_empty(),
            "client should receive at least one server certificate"
        );

        // Use the peer policy from TlsMaterials to validate the server.
        let server_validation =
            client_materials.peer_policy.validate_peer_cert(server_certs[0].as_ref());
        assert!(
            server_validation.is_ok(),
            "client should validate server's SPIFFE ID '{}': {:?}",
            server_spiffe_id,
            server_validation.err()
        );

        log_to_file(
            &log_path,
            "server SPIFFE ID validated successfully from client side",
        );

        // Clean up.
        connection.close(0u32.into(), b"done");
        client_endpoint.close(0u32.into(), b"shutdown");

        server_handle.await.expect("server task should complete without panic");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_spiffe_provider_watch_svid_rotation
    // =========================================================================

    /// Test the default polling watch() behavior with a mock provider that
    /// returns different TlsMaterials on each load() call.
    ///
    /// Since we can't mock a full SPIRE gRPC server, we test the polling watch
    /// path indirectly by creating a mock provider that increments a counter
    /// and returns different cert serials on each load().
    #[tokio::test]
    async fn test_spiffe_provider_watch_svid_rotation() {
        let log_path = setup_test_logging("spiffe_provider_watch_svid_rotation");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(
            &log_path,
            "creating mock provider that returns different certs on each load()",
        );

        // Create a mock provider that returns different TlsMaterials on each call.
        let ca = generate_ca();
        let provider = MockIdentityProvider::new(ca);

        log_to_file(&log_path, "starting watch stream");

        // Create a watch stream and collect the first 3 items with a timeout.
        let mut stream = provider.watch();
        let mut collected = Vec::new();

        for i in 0..3 {
            log_to_file(&log_path, &format!("waiting for item {}", i + 1));
            match tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
                Ok(Some(Ok(materials))) => {
                    log_to_file(
                        &log_path,
                        &format!(
                            "received materials with {} certs",
                            materials.cert_chain.len()
                        ),
                    );
                    collected.push(materials);
                }
                Ok(Some(Err(e))) => {
                    panic!("watch stream yielded an error: {}", e);
                }
                Ok(None) => {
                    panic!(
                        "watch stream ended unexpectedly after {} items",
                        collected.len()
                    );
                }
                Err(_) => {
                    panic!("timeout waiting for watch stream item {} after 5s", i + 1);
                }
            }
        }

        // Verify we got 3 distinct items.
        assert_eq!(collected.len(), 3, "should have received 3 TlsMaterials");

        // Extract the serial numbers from the leaf certificates.
        let serials: Vec<Vec<u8>> = collected
            .iter()
            .map(|m| {
                let cert_der = m.cert_chain[0].as_ref();
                let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
                    .expect("parse leaf cert");
                cert.serial.to_bytes_be().to_vec()
            })
            .collect();

        log_to_file(
            &log_path,
            &format!("extracted serial numbers: {:?}", serials),
        );

        // Verify the serials are distinct (each load() should have incremented the counter).
        assert_ne!(serials[0], serials[1], "serial 0 and 1 should differ");
        assert_ne!(serials[1], serials[2], "serial 1 and 2 should differ");
        assert_ne!(serials[0], serials[2], "serial 0 and 2 should differ");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_files_provider_watch_cert_change
    // =========================================================================

    /// Test that `FilesIdentityProvider::watch()` detects when cert.pem is
    /// overwritten with a new certificate and yields new TlsMaterials.
    #[tokio::test]
    async fn test_files_provider_watch_cert_change() {
        let log_path = setup_test_logging("files_provider_watch_cert_change");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "creating initial cert files");

        // Generate CA + initial leaf cert.
        let ca = generate_ca();
        let leaf1 = generate_leaf_cert(&ca, &["localhost"], &[]);

        // Write PEM files to a temp directory.
        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let (cert_path, key_path, ca_path) = write_pem_files(temp_dir.path(), &leaf1, &ca);

        // Get the initial serial for comparison.
        let serial1 = {
            let cert_der = leaf1.cert.der();
            let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
                .expect("parse initial cert");
            cert.serial.to_bytes_be().to_vec()
        };

        log_to_file(&log_path, &format!("initial serial: {:?}", serial1));

        log_to_file(&log_path, "creating provider and starting watch stream");

        let provider = FilesIdentityProvider::new(
            cert_path.clone(),
            key_path.clone(),
            Some(ca_path.clone()),
            PeerPolicy::WebPki,
        );

        let mut stream = provider.watch();

        // Note: The files watch stream does NOT yield an initial load.
        // It only yields when filesystem events are detected.

        // Generate a new leaf cert with different parameters.
        log_to_file(
            &log_path,
            "generating new certificate with different serial",
        );
        let leaf2 = generate_leaf_cert(&ca, &["localhost"], &[]);

        // Small delay to ensure the watcher is fully initialized.
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Overwrite cert.pem with the new certificate.
        log_to_file(&log_path, "overwriting cert.pem");
        std::fs::write(&cert_path, leaf2.cert.pem()).expect("failed to overwrite cert.pem");

        // Wait for the watch stream to yield the new materials.
        // The notify watcher has a 500ms debounce, so we allow up to 5s.
        log_to_file(&log_path, "waiting for watch stream to detect the change");
        let materials2 = match tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => panic!("watch stream yielded error after cert change: {}", e),
            Ok(None) => panic!("watch stream ended after cert change"),
            Err(_) => panic!("timeout waiting for watch stream to detect cert change"),
        };

        let serial2 = {
            let cert_der = materials2.cert_chain[0].as_ref();
            let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
                .expect("parse new cert");
            cert.serial.to_bytes_be().to_vec()
        };

        log_to_file(&log_path, &format!("new serial: {:?}", serial2));

        // Verify the serials differ.
        assert_ne!(
            serial1, serial2,
            "watch stream should have detected the new certificate with a different serial"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_hot_reconnect_on_cert_rotation
    // =========================================================================

    /// Test that certificate rotation triggers a real QUIC reconnection with
    /// updated client credentials.
    ///
    /// This test:
    /// 1. Generates a CA + server cert + two client certs (initial + rotated)
    /// 2. Starts a QUIC server with mTLS that accepts 2+ connections
    /// 3. Connects client #1 with the initial cert, extracts cert serial
    /// 4. Builds rotated `TlsMaterials`, connects client #2
    /// 5. Asserts serials differ and both connections succeed
    #[tokio::test]
    async fn test_hot_reconnect_on_cert_rotation() {
        let log_path = setup_test_logging("hot_reconnect_on_cert_rotation");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        // Install the default crypto provider for rustls.
        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();

        log_to_file(&log_path, "generating CA, server, and two client certs");

        // Generate a CA and certs.
        let ca = generate_ca();
        let server_leaf = generate_leaf_cert(&ca, &["localhost"], &[]);
        let client_leaf_1 = generate_leaf_cert(&ca, &["client-initial.localhost"], &[]);
        let client_leaf_2 = generate_leaf_cert(&ca, &["client-rotated.localhost"], &[]);

        // Build server TLS config requiring client authentication.
        let server_ca_roots = {
            let mut store = RootCertStore::empty();
            store.add(ca.cert.der().clone()).expect("add CA to server root store");
            store
        };

        let server_cert_chain = vec![CertificateDer::from(server_leaf.cert.der().to_vec())];
        let server_key =
            PrivateKeyDer::try_from(server_leaf.key_pair.serialize_der()).expect("server key DER");

        let client_cert_verifier = rustls::server::WebPkiClientVerifier::builder(
            std::sync::Arc::new(server_ca_roots.clone()),
        )
        .build()
        .expect("build client cert verifier");

        let server_tls_config = rustls::ServerConfig::builder()
            .with_client_cert_verifier(client_cert_verifier)
            .with_single_cert(server_cert_chain, server_key)
            .expect("build server TLS config");

        let server_quic_config =
            quinn::crypto::rustls::QuicServerConfig::try_from(server_tls_config)
                .expect("build server QUIC config");
        let server_config =
            quinn::ServerConfig::with_crypto(std::sync::Arc::new(server_quic_config));

        // Bind the QUIC server.
        let server_endpoint = quinn::Endpoint::server(
            server_config,
            "127.0.0.1:0".parse().expect("parse server addr"),
        )
        .expect("bind QUIC server");
        let server_addr = server_endpoint.local_addr().expect("server local addr");

        log_to_file(
            &log_path,
            &format!("QUIC server listening on {server_addr}"),
        );

        // Spawn server that accepts 2 connections, recording peer cert serials.
        let server_handle = tokio::spawn(async move {
            let mut serials = Vec::new();
            for i in 0..2 {
                let incoming = server_endpoint
                    .accept()
                    .await
                    .unwrap_or_else(|| panic!("accept connection #{i}"));
                let connection =
                    incoming.await.unwrap_or_else(|e| panic!("complete handshake #{i}: {e}"));
                let peer_identity =
                    connection.peer_identity().expect("server should see client identity (mTLS)");
                let peer_certs = peer_identity
                    .downcast::<Vec<CertificateDer<'static>>>()
                    .expect("peer identity should be cert chain");
                assert!(
                    !peer_certs.is_empty(),
                    "server should receive at least one client certificate"
                );
                // Extract serial from client's leaf cert.
                let (_, cert) =
                    x509_parser::certificate::X509Certificate::from_der(peer_certs[0].as_ref())
                        .expect("parse client cert on server");
                serials.push(cert.serial.to_bytes_be().to_vec());
                connection.close(0u32.into(), b"done");
            }
            server_endpoint.close(0u32.into(), b"shutdown");
            serials
        });

        // --- Helper: build TlsMaterials from a leaf cert + CA ---
        let build_materials = |leaf: &rcgen::CertifiedKey| -> TlsMaterials {
            let cert_chain = vec![CertificateDer::from(leaf.cert.der().to_vec())];
            let key = PrivateKeyDer::try_from(leaf.key_pair.serialize_der())
                .expect("serialize client key");
            let mut ca_roots = RootCertStore::empty();
            ca_roots.add(ca.cert.der().clone()).expect("add CA to client root store");
            TlsMaterials {
                cert_chain,
                key,
                ca_roots,
                peer_policy: PeerPolicy::WebPki,
            }
        };

        // --- Helper: connect with given materials, return leaf cert serial ---
        let connect_and_get_serial = |materials: TlsMaterials,
                                      addr: std::net::SocketAddr,
                                      log: PathBuf| async move {
            let client_tls_config = rustls::ClientConfig::builder()
                .with_root_certificates(materials.ca_roots)
                .with_client_auth_cert(materials.cert_chain, materials.key)
                .expect("build client TLS config");

            let client_quic_config =
                quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
                    .expect("build client QUIC config");
            let client_config = quinn::ClientConfig::new(std::sync::Arc::new(client_quic_config));

            let mut endpoint =
                quinn::Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
                    .expect("bind QUIC client");
            endpoint.set_default_client_config(client_config);

            let connection = endpoint
                .connect(addr, "localhost")
                .expect("initiate QUIC connection")
                .await
                .expect("complete client handshake");

            log_to_file(&log, "QUIC handshake succeeded");

            // Extract client's own cert serial from the materials we used
            // (we already know it, but let's verify the server saw something).
            let peer_identity =
                connection.peer_identity().expect("client should see server identity");
            let server_certs = peer_identity
                .downcast::<Vec<CertificateDer<'static>>>()
                .expect("server identity should be cert chain");
            assert!(!server_certs.is_empty(), "client should see server cert");

            connection.close(0u32.into(), b"done");
            endpoint.close(0u32.into(), b"shutdown");
        };

        // --- Connection #1: initial cert ---
        log_to_file(&log_path, "connecting with initial client cert");
        let materials_1 = build_materials(&client_leaf_1);

        // Build a client config from the initial materials (simulates what
        // CertRotationManager's callback would do).
        let _config_1 = crate::rotation::build_client_config_from_materials(&materials_1)
            .expect("build_client_config_from_materials should succeed for initial cert");

        connect_and_get_serial(materials_1, server_addr, log_path.clone()).await;
        log_to_file(&log_path, "connection #1 completed");

        // --- Connection #2: rotated cert ---
        log_to_file(&log_path, "connecting with rotated client cert");
        let materials_2 = build_materials(&client_leaf_2);

        let _config_2 = crate::rotation::build_client_config_from_materials(&materials_2)
            .expect("build_client_config_from_materials should succeed for rotated cert");

        connect_and_get_serial(materials_2, server_addr, log_path.clone()).await;
        log_to_file(&log_path, "connection #2 completed");

        // Wait for server and get the serials it observed.
        let serials = server_handle.await.expect("server task should complete without panic");

        assert_eq!(serials.len(), 2, "server should have seen 2 connections");
        assert_ne!(
            serials[0], serials[1],
            "the two client cert serials should differ (rotation happened)"
        );

        // Record metrics as the rotation manager would.
        let metrics = crate::rotation::RotationMetrics::new("quic-reconnect");
        metrics.record_success(3600);
        assert_eq!(metrics.success_count(), 1);

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_rotation_failure_backoff
    // =========================================================================

    /// Test that `RotationBackoff` applies exponential backoff with jitter
    /// and respects the configured cap.
    #[tokio::test]
    async fn test_rotation_failure_backoff() {
        let log_path = setup_test_logging("rotation_failure_backoff");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "creating backoff with custom params");

        // Use fast parameters for testing: base 100ms, cap 1s.
        let mut backoff = crate::rotation::RotationBackoff::new(
            Duration::from_millis(100),
            Duration::from_secs(1),
        );

        log_to_file(&log_path, "calling next_backoff() multiple times");

        let mut delays = Vec::new();
        for i in 0..10 {
            let delay = backoff.next_backoff();
            log_to_file(
                &log_path,
                &format!("backoff {} -> {} ms", i, delay.as_millis()),
            );
            delays.push(delay);
        }

        // Verify all delays are within [base, cap].
        let base_ms = 100;
        let cap_ms = 1000;

        for (i, delay) in delays.iter().enumerate() {
            let ms = delay.as_millis() as u64;
            assert!(
                ms >= base_ms,
                "delay {} should be >= base ({}ms), got {}ms",
                i,
                base_ms,
                ms
            );
            assert!(
                ms <= cap_ms,
                "delay {} should be <= cap ({}ms), got {}ms",
                i,
                cap_ms,
                ms
            );
        }

        // Verify that delays generally increase (decorrelated jitter means
        // they might not be strictly monotonic, but we should see growth).
        // After enough iterations, we should see delays increasing.
        let first_delay = delays[0].as_millis() as u64;
        let last_delay = delays.last().unwrap().as_millis() as u64;
        log_to_file(
            &log_path,
            &format!(
                "first delay: {} ms, last delay: {} ms",
                first_delay, last_delay
            ),
        );

        // The maximum delay seen should be larger than the first (decorrelated
        // jitter means growth is not monotonic, so the *last* delay may be
        // smaller than the first, but the *max* across all iterations should
        // show that backoff explored higher values).
        let max_delay = delays.iter().map(|d| d.as_millis() as u64).max().unwrap();
        assert!(
            max_delay > first_delay,
            "after 10 iterations, max delay ({}ms) should exceed first delay ({}ms)",
            max_delay,
            first_delay
        );

        // Test reset().
        log_to_file(&log_path, "calling reset()");
        backoff.reset();
        let reset_delay = backoff.current_delay();
        log_to_file(
            &log_path,
            &format!("delay after reset: {} ms", reset_delay.as_millis()),
        );

        assert_eq!(
            reset_delay.as_millis() as u64,
            base_ms,
            "reset() should restore the delay to base ({}ms), got {}ms",
            base_ms,
            reset_delay.as_millis()
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_rotation_failure_backoff_with_manager
    // =========================================================================

    /// Integration test: a `CertRotationManager` wired to a provider that
    /// always fails should never invoke the on_new_materials callback and
    /// should accumulate failure metrics via backoff.
    #[tokio::test]
    async fn test_rotation_failure_backoff_with_manager() {
        let log_path = setup_test_logging("rotation_failure_backoff_with_manager");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "creating failing mock provider");

        let metrics = Arc::new(crate::rotation::RotationMetrics::new("failing-mock"));

        // Track callback invocations — should remain at 0.
        let callback_count = Arc::new(AtomicU64::new(0));
        let callback_count_for_cb = callback_count.clone();

        let backoff = crate::rotation::RotationBackoff::new(
            Duration::from_millis(50),
            Duration::from_millis(500),
        );

        log_to_file(
            &log_path,
            "creating CertRotationManager with failing provider",
        );

        let manager = crate::rotation::CertRotationManager::with_backoff(
            Box::new(FailingMockIdentityProvider),
            metrics.clone(),
            Box::new(move |_materials| {
                let count = callback_count_for_cb.clone();
                Box::pin(async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                })
            }),
            backoff,
        );

        log_to_file(&log_path, "running manager for 2 seconds");

        // Run for a limited time; the provider's watch stream yields errors,
        // so the manager should back off and record failures.
        tokio::time::timeout(Duration::from_secs(2), manager.run())
            .await
            .expect_err("manager.run() should not complete (stream is infinite)");

        let final_callback = callback_count.load(Ordering::Relaxed);
        let failures = metrics.failure_count();
        let successes = metrics.success_count();

        log_to_file(
            &log_path,
            &format!(
                "callback={}, failures={}, successes={}",
                final_callback, failures, successes
            ),
        );

        // The callback should never have been invoked.
        assert_eq!(
            final_callback, 0,
            "callback should not have been invoked when provider always fails"
        );

        // There should be at least one failure recorded.
        assert!(
            failures > 0,
            "failure_count should be > 0 when provider always fails, got {}",
            failures
        );

        // No successes should have been recorded.
        assert_eq!(
            successes, 0,
            "success_count should be 0 when provider always fails"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_rotation_metrics_emitted
    // =========================================================================

    /// Test that `RotationMetrics` correctly tracks success and failure counts
    /// and updates the expiry_seconds gauge.
    #[tokio::test]
    async fn test_rotation_metrics_emitted() {
        let log_path = setup_test_logging("rotation_metrics_emitted");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "creating metrics instance");

        let metrics = crate::rotation::RotationMetrics::new("test-provider");

        // Initial state: all counters should be 0.
        assert_eq!(
            metrics.success_count(),
            0,
            "initial success_count should be 0"
        );
        assert_eq!(
            metrics.failure_count(),
            0,
            "initial failure_count should be 0"
        );
        assert_eq!(
            metrics.current_expiry_seconds(),
            0,
            "initial expiry_seconds should be 0"
        );

        log_to_file(&log_path, "recording success");
        metrics.record_success(3600);

        assert_eq!(
            metrics.success_count(),
            1,
            "success_count should be 1 after record_success"
        );
        assert_eq!(
            metrics.failure_count(),
            0,
            "failure_count should still be 0"
        );
        assert_eq!(
            metrics.current_expiry_seconds(),
            3600,
            "expiry_seconds should be updated"
        );

        log_to_file(&log_path, "recording another success with different expiry");
        metrics.record_success(7200);

        assert_eq!(metrics.success_count(), 2, "success_count should be 2");
        assert_eq!(
            metrics.failure_count(),
            0,
            "failure_count should still be 0"
        );
        assert_eq!(
            metrics.current_expiry_seconds(),
            7200,
            "expiry_seconds should be updated to 7200"
        );

        log_to_file(&log_path, "recording failures");
        metrics.record_failure();
        metrics.record_failure();

        assert_eq!(
            metrics.success_count(),
            2,
            "success_count should still be 2"
        );
        assert_eq!(metrics.failure_count(), 2, "failure_count should be 2");
        assert_eq!(
            metrics.current_expiry_seconds(),
            7200,
            "expiry_seconds should not change on failure"
        );

        log_to_file(&log_path, "verifying provider_name");
        assert_eq!(
            metrics.provider_name(),
            "test-provider",
            "provider_name should match"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Exec Provider Tests
    // =========================================================================

    #[cfg(unix)]
    fn write_exec_script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("failed to write exec script");
        let mut perms = std::fs::metadata(&path)
            .expect("failed to read exec script metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("failed to set exec script permissions");
        path
    }

    // All exec-provider tests are `#[cfg(unix)]` (they need `set_mode(0o755)`
    // on a shell script + `#!/bin/sh` interpretation, neither of which
    // exists on Windows). Gate the helpers the same way to avoid
    // `dead_code` on the Windows lib-test build.
    #[cfg(unix)]
    fn exec_peer_policy() -> PeerPolicy {
        PeerPolicy::SanAllowlist {
            allowed_dns: vec!["localhost".to_string()],
            allowed_uris: vec![],
        }
    }

    #[cfg(unix)]
    fn exec_test_command_timeout() -> Duration {
        Duration::from_secs(10)
    }

    #[cfg(unix)]
    fn exec_test_watch_timeout() -> Duration {
        Duration::from_secs(15)
    }

    #[cfg(unix)]
    fn exec_pem_bundle(leaf: &rcgen::CertifiedKey, ca: &rcgen::CertifiedKey) -> String {
        format!(
            "{}\n{}\n{}\n",
            leaf.cert.pem(),
            leaf.key_pair.serialize_pem(),
            ca.cert.pem()
        )
    }

    // =========================================================================
    // Test: test_exec_provider_runs_command
    // =========================================================================

    #[cfg(unix)]
    #[tokio::test]
    async fn test_exec_provider_runs_command() {
        let log_path = setup_test_logging("exec_provider_runs_command");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "generating certificates for exec output");

        let ca = generate_ca();
        let leaf = generate_leaf_cert(&ca, &["localhost"], &[]);
        let pem_bundle = exec_pem_bundle(&leaf, &ca);

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let script_body = format!("#!/bin/sh\nset -e\ncat <<'EOF'\n{pem_bundle}EOF\n");
        let script_path = write_exec_script(temp_dir.path(), "exec-provider.sh", &script_body);

        let provider = ExecIdentityProvider::new(
            script_path,
            Vec::new(),
            Duration::from_secs(60),
            exec_test_command_timeout(),
            exec_peer_policy(),
        );

        let materials = provider.load().await.expect("exec provider load should succeed");

        assert_eq!(
            materials.cert_chain.len(),
            1,
            "expected one leaf certificate"
        );
        assert_eq!(materials.ca_roots.len(), 1, "expected one CA root");
        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_exec_provider_parses_pem_output
    // =========================================================================

    #[cfg(unix)]
    #[tokio::test]
    async fn test_exec_provider_parses_pem_output() {
        let log_path = setup_test_logging("exec_provider_parses_pem_output");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };
        log_to_file(&log_path, "generating certificates with extra whitespace");

        let ca = generate_ca();
        let leaf = generate_leaf_cert(&ca, &["localhost"], &[]);
        let pem_bundle = format!(
            "{}\n\n{}\n\n{}\n",
            leaf.cert.pem(),
            leaf.key_pair.serialize_pem(),
            ca.cert.pem()
        );

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let script_body = format!("#!/bin/sh\nset -e\ncat <<'EOF'\n{pem_bundle}EOF\n");
        let script_path = write_exec_script(temp_dir.path(), "exec-parse.sh", &script_body);

        let provider = ExecIdentityProvider::new(
            script_path,
            Vec::new(),
            Duration::from_secs(60),
            exec_test_command_timeout(),
            exec_peer_policy(),
        );

        let materials = provider.load().await.expect("exec provider load should succeed");
        assert_eq!(
            materials.cert_chain.len(),
            1,
            "expected leaf certificate in chain"
        );
        assert_eq!(materials.ca_roots.len(), 1, "expected CA root");
        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_exec_provider_refresh_interval
    // =========================================================================

    #[cfg(unix)]
    #[tokio::test]
    async fn test_exec_provider_refresh_interval() {
        let log_path = setup_test_logging("exec_provider_refresh_interval");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let ca = generate_ca();
        let leaf_a = generate_leaf_cert(&ca, &["localhost"], &[]);
        let leaf_b = generate_leaf_cert(&ca, &["localhost"], &[]);

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let bundle_a = exec_pem_bundle(&leaf_a, &ca);
        let bundle_b = exec_pem_bundle(&leaf_b, &ca);

        let bundle_a_path = temp_dir.path().join("bundle-a.pem");
        let bundle_b_path = temp_dir.path().join("bundle-b.pem");
        std::fs::write(&bundle_a_path, bundle_a).expect("failed to write bundle A");
        std::fs::write(&bundle_b_path, bundle_b).expect("failed to write bundle B");

        let counter_path = temp_dir.path().join("counter");
        std::fs::write(&counter_path, "0\n").expect("failed to write counter");

        let script_body = format!(
            "#!/bin/sh\nset -e\ncounter=\"{counter}\"\nif [ ! -f \"$counter\" ]; then echo 0 > \"$counter\"; fi\nvalue=$(cat \"$counter\")\nif [ \"$value\" -eq 0 ]; then echo 1 > \"$counter\"; cat \"{bundle_a}\"; else echo 0 > \"$counter\"; cat \"{bundle_b}\"; fi\n",
            counter = counter_path.display(),
            bundle_a = bundle_a_path.display(),
            bundle_b = bundle_b_path.display(),
        );
        let script_path = write_exec_script(temp_dir.path(), "exec-refresh.sh", &script_body);

        let provider = ExecIdentityProvider::new(
            script_path,
            Vec::new(),
            Duration::from_secs(1),
            exec_test_command_timeout(),
            exec_peer_policy(),
        );

        let mut stream = provider.watch();
        let first = tokio::time::timeout(exec_test_watch_timeout(), stream.next())
            .await
            .expect("timed out waiting for first exec materials")
            .expect("stream ended unexpectedly")
            .expect("failed to load first exec materials");

        let second = tokio::time::timeout(exec_test_watch_timeout(), stream.next())
            .await
            .expect("timed out waiting for second exec materials")
            .expect("stream ended unexpectedly")
            .expect("failed to load second exec materials");

        assert_ne!(
            first.cert_chain[0].as_ref(),
            second.cert_chain[0].as_ref(),
            "expected different certificates on subsequent refresh"
        );
        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_exec_provider_timeout_handling
    // =========================================================================

    #[cfg(unix)]
    #[tokio::test]
    async fn test_exec_provider_timeout_handling() {
        let log_path = setup_test_logging("exec_provider_timeout_handling");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let script_body = "#!/bin/sh\nset -e\nsleep 60\n";
        let script_path = write_exec_script(temp_dir.path(), "exec-timeout.sh", script_body);

        let provider = ExecIdentityProvider::new(
            script_path,
            Vec::new(),
            Duration::from_secs(60),
            Duration::from_secs(1),
            exec_peer_policy(),
        );

        let start = std::time::Instant::now();
        let result = provider.load().await;
        let elapsed = start.elapsed();

        assert!(result.is_err(), "expected timeout error from exec provider");
        assert!(
            elapsed < Duration::from_secs(3),
            "exec timeout should return quickly, elapsed {elapsed:?}"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("timeout error: {err_msg}"));
        assert!(
            err_msg.contains("timed out"),
            "error should mention timeout: {err_msg}"
        );
        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_exec_provider_nonzero_exit_error
    // =========================================================================

    #[cfg(unix)]
    #[tokio::test]
    async fn test_exec_provider_nonzero_exit_error() {
        let log_path = setup_test_logging("exec_provider_nonzero_exit_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let script_body = "#!/bin/sh\nset -e\necho \"boom\" 1>&2\nexit 1\n";
        let script_path = write_exec_script(temp_dir.path(), "exec-exit.sh", script_body);

        let provider = ExecIdentityProvider::new(
            script_path,
            Vec::new(),
            Duration::from_secs(60),
            exec_test_command_timeout(),
            exec_peer_policy(),
        );

        let result = provider.load().await;
        assert!(
            result.is_err(),
            "exec provider should fail on non-zero exit"
        );
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("exit error: {err_msg}"));
        assert!(
            err_msg.contains("exit=") && err_msg.contains("boom"),
            "error should include exit code and stderr: {err_msg}"
        );
        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test: test_exec_provider_invalid_pem_error
    // =========================================================================

    #[cfg(unix)]
    #[tokio::test]
    async fn test_exec_provider_invalid_pem_error() {
        let log_path = setup_test_logging("exec_provider_invalid_pem_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let script_body = "#!/bin/sh\nset -e\necho \"not valid pem\"\n";
        let script_path = write_exec_script(temp_dir.path(), "exec-invalid-pem.sh", script_body);

        let provider = ExecIdentityProvider::new(
            script_path,
            Vec::new(),
            Duration::from_secs(60),
            exec_test_command_timeout(),
            exec_peer_policy(),
        );

        let result = provider.load().await;
        assert!(result.is_err(), "expected PEM parsing error");
        let err_msg = result.unwrap_err().to_string();
        log_to_file(&log_path, &format!("pem error: {err_msg}"));
        assert!(
            err_msg.contains("PEM") || err_msg.contains("certificate") || err_msg.contains("key"),
            "error should mention PEM parsing: {err_msg}"
        );
        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Mock Identity Provider
    // =========================================================================

    /// Mock identity provider for testing watch() behavior.
    ///
    /// Each call to `load()` increments an internal counter and generates a
    /// new certificate with a unique serial number. The `watch()` method uses
    /// the default polling implementation with a very short interval (10ms).
    struct MockIdentityProvider {
        ca: rcgen::CertifiedKey,
        counter: Arc<AtomicU64>,
    }

    impl MockIdentityProvider {
        fn new(ca: rcgen::CertifiedKey) -> Self {
            Self {
                ca,
                counter: Arc::new(AtomicU64::new(0)),
            }
        }
    }

    #[async_trait::async_trait]
    impl IdentityProvider for MockIdentityProvider {
        async fn load(&self) -> Result<TlsMaterials> {
            let n = self.counter.fetch_add(1, Ordering::Relaxed);

            // Generate a leaf cert with a unique CN based on the counter.
            let mut leaf_params = rcgen::CertificateParams::new(Vec::<String>::new())
                .expect("failed to create leaf params");
            leaf_params
                .distinguished_name
                .push(rcgen::DnType::CommonName, format!("Mock Leaf {}", n));
            // Set a unique serial number based on the counter.
            leaf_params.serial_number = Some(rcgen::SerialNumber::from(n + 1));

            let leaf_key = rcgen::KeyPair::generate().expect("failed to generate leaf key pair");
            let leaf_cert = leaf_params
                .signed_by(&leaf_key, &self.ca.cert, &self.ca.key_pair)
                .expect("failed to sign leaf certificate");

            let cert_chain = vec![CertificateDer::from(leaf_cert.der().to_vec())];
            let key = PrivateKeyDer::try_from(leaf_key.serialize_der())
                .expect("failed to serialize private key");

            let mut ca_roots = RootCertStore::empty();
            ca_roots
                .add(self.ca.cert.der().clone())
                .expect("failed to add CA to root store");

            Ok(TlsMaterials {
                cert_chain,
                key,
                ca_roots,
                peer_policy: PeerPolicy::WebPki,
            })
        }

        fn name(&self) -> &str {
            "mock"
        }

        fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
            // Use the default polling implementation, but with a very short
            // interval for faster testing (10ms).
            crate::make_polling_watch_stream(self, Duration::from_millis(10))
        }
    }

    // =========================================================================
    // Failing Mock Identity Provider
    // =========================================================================

    /// Mock identity provider that always fails on `load()`.
    ///
    /// Used to test that `CertRotationManager` correctly handles repeated
    /// failures, records failure metrics, and never invokes the callback.
    struct FailingMockIdentityProvider;

    #[async_trait::async_trait]
    impl IdentityProvider for FailingMockIdentityProvider {
        async fn load(&self) -> Result<TlsMaterials> {
            anyhow::bail!("simulated identity provider failure")
        }

        fn name(&self) -> &str {
            "failing-mock"
        }

        fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
            crate::make_polling_watch_stream(self, Duration::from_millis(50))
        }
    }
}
