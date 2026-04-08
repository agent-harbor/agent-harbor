// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Certificate rotation manager and supporting infrastructure.
//!
//! This module provides:
//!
//! - [`CertRotationManager`]: Drives the `watch()` stream from an
//!   [`IdentityProvider`], builds new `rustls::ClientConfig` instances on
//!   rotation, and invokes a user-supplied reconnection callback.
//!
//! - [`RotationBackoff`]: Exponential backoff with jitter for repeated
//!   rotation failures.  Parameters: initial delay 1 s, max delay 60 s,
//!   full-jitter (Decorrelated Jitter from AWS Architecture Blog).
//!   Reference: <https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>
//!
//! - [`RotationMetrics`]: Lightweight, atomic counters and gauges suitable
//!   for both production Prometheus exposition and in-process test assertions:
//!   - `certificate_rotation_total{provider, status}` -- counter
//!   - `certificate_expiry_seconds` -- gauge (seconds until leaf cert expires)
//!
//! # Design Rationale
//!
//! The rotation manager is deliberately decoupled from any specific transport
//! (QUIC, TCP, etc.).  It accepts a generic async callback (`on_new_materials`)
//! so the caller decides how to drain old connections and establish new ones.
//! This keeps the identity-provider crate transport-agnostic.
//!
//! Metrics use `AtomicU64` rather than pulling in a heavy metrics framework
//! so that tests can assert on counter values without framework plumbing.
//! If a full Prometheus registry is desired later, the `RotationMetrics` can
//! be wrapped in an adapter that exposes the values to prometheus-client.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio_stream::StreamExt;
use tracing::{debug, error, info, warn};

use crate::{IdentityProvider, TlsMaterials};

// =============================================================================
// Rotation Metrics
// =============================================================================

/// Lightweight rotation metrics using atomic counters/gauges.
///
/// These metrics can be read from any thread without locks.  The counters
/// use relaxed ordering because absolute precision across threads is not
/// required -- we care about eventual consistency for dashboards and test
/// assertions.
///
/// Metric names follow the Prometheus naming conventions:
/// - `certificate_rotation_total` -- counter with labels `{provider, status}`
/// - `certificate_expiry_seconds` -- gauge showing seconds until the leaf
///   certificate expires (0 if unknown)
///
/// Reference: <https://prometheus.io/docs/practices/naming/>
#[derive(Debug)]
pub struct RotationMetrics {
    /// Total number of successful certificate rotations.
    pub rotation_success: AtomicU64,

    /// Total number of failed certificate rotation attempts.
    pub rotation_failure: AtomicU64,

    /// Seconds until the current leaf certificate expires.
    /// Stored as an integer (truncated); 0 means unknown or expired.
    pub expiry_seconds: AtomicU64,

    /// Provider name label for metric identification.
    provider_name: String,
}

impl RotationMetrics {
    /// Create a new metrics instance for the given provider name.
    pub fn new(provider_name: impl Into<String>) -> Self {
        Self {
            rotation_success: AtomicU64::new(0),
            rotation_failure: AtomicU64::new(0),
            expiry_seconds: AtomicU64::new(0),
            provider_name: provider_name.into(),
        }
    }

    /// Record a successful rotation and update the expiry gauge.
    pub fn record_success(&self, expiry_secs: u64) {
        self.rotation_success.fetch_add(1, Ordering::Relaxed);
        self.expiry_seconds.store(expiry_secs, Ordering::Relaxed);
        debug!(
            provider = %self.provider_name,
            certificate_rotation_total_success = self.rotation_success.load(Ordering::Relaxed),
            certificate_expiry_seconds = expiry_secs,
            "rotation metric: success"
        );
    }

    /// Record a failed rotation attempt.
    pub fn record_failure(&self) {
        self.rotation_failure.fetch_add(1, Ordering::Relaxed);
        debug!(
            provider = %self.provider_name,
            certificate_rotation_total_failure = self.rotation_failure.load(Ordering::Relaxed),
            "rotation metric: failure"
        );
    }

    /// Return the provider name label.
    pub fn provider_name(&self) -> &str {
        &self.provider_name
    }

    /// Return total successful rotations (relaxed read).
    pub fn success_count(&self) -> u64 {
        self.rotation_success.load(Ordering::Relaxed)
    }

    /// Return total failed rotations (relaxed read).
    pub fn failure_count(&self) -> u64 {
        self.rotation_failure.load(Ordering::Relaxed)
    }

    /// Return the current certificate expiry gauge (relaxed read).
    pub fn current_expiry_seconds(&self) -> u64 {
        self.expiry_seconds.load(Ordering::Relaxed)
    }
}

// =============================================================================
// Exponential Backoff
// =============================================================================

/// Exponential backoff with decorrelated jitter for rotation retries.
///
/// The algorithm is the "Decorrelated Jitter" variant from the AWS
/// Architecture Blog which avoids thundering-herd problems:
///
/// ```text
/// sleep = min(cap, random_between(base, sleep * 3))
/// ```
///
/// On each successful rotation the backoff resets to the initial delay.
///
/// Reference: <https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>
#[derive(Debug, Clone)]
pub struct RotationBackoff {
    /// Base / initial delay.
    base: Duration,

    /// Maximum delay cap.
    cap: Duration,

    /// Current sleep duration (grows on failure, resets on success).
    current: Duration,

    /// Simple PRNG state to ensure different jitter on consecutive calls,
    /// even when they happen within the same clock tick.
    rng_state: u64,
}

impl RotationBackoff {
    /// Default initial delay (1 second).
    pub const DEFAULT_BASE: Duration = Duration::from_secs(1);

    /// Default maximum delay cap (60 seconds).
    pub const DEFAULT_CAP: Duration = Duration::from_secs(60);

    /// Create a new backoff with the given base and cap.
    pub fn new(base: Duration, cap: Duration) -> Self {
        // Seed the PRNG from the current time.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as u64;
        Self {
            base,
            cap,
            current: base,
            rng_state: seed,
        }
    }

    /// Create a backoff with the default parameters (1 s base, 60 s cap).
    pub fn default_params() -> Self {
        Self::new(Self::DEFAULT_BASE, Self::DEFAULT_CAP)
    }

    /// Return the next backoff delay after a failure and advance state.
    ///
    /// Uses decorrelated jitter: the next delay is a random value between
    /// `base` and `3 * current`, capped at `cap`.
    pub fn next_backoff(&mut self) -> Duration {
        // Decorrelated jitter: random in [base, current * 3], capped.
        let upper = self.current.as_millis() as u64 * 3;
        let base_ms = self.base.as_millis() as u64;
        let cap_ms = self.cap.as_millis() as u64;

        // Advance the internal xorshift64 PRNG to get jitter.
        // This is intentionally not cryptographically secure -- jitter
        // only needs to decorrelate retries, not resist adversaries.
        // Using internal state avoids flakiness from clock granularity
        // when calls happen within the same nanosecond tick.
        self.rng_state ^= self.rng_state << 13;
        self.rng_state ^= self.rng_state >> 7;
        self.rng_state ^= self.rng_state << 17;

        let range = upper.saturating_sub(base_ms).max(1);
        let jittered = base_ms + (self.rng_state % range);
        let clamped = jittered.min(cap_ms);

        self.current = Duration::from_millis(clamped);
        self.current
    }

    /// Reset the backoff to the initial delay (called after a success).
    pub fn reset(&mut self) {
        self.current = self.base;
    }

    /// Return the current delay without advancing (for test inspection).
    pub fn current_delay(&self) -> Duration {
        self.current
    }

    /// Return the base delay.
    pub fn base(&self) -> Duration {
        self.base
    }

    /// Return the cap delay.
    pub fn cap(&self) -> Duration {
        self.cap
    }
}

impl Default for RotationBackoff {
    fn default() -> Self {
        Self::default_params()
    }
}

// =============================================================================
// Certificate Expiry Extraction
// =============================================================================

/// Extract the "seconds until expiry" from the leaf certificate in a
/// `TlsMaterials` value.
///
/// Parses the leaf (first) certificate's `notAfter` field and returns
/// the number of seconds from `now` until that time.  Returns 0 if the
/// certificate is already expired or cannot be parsed.
pub fn extract_expiry_seconds(materials: &TlsMaterials) -> u64 {
    use x509_parser::prelude::FromDer;

    let leaf_der = match materials.cert_chain.first() {
        Some(cert) => cert.as_ref(),
        None => return 0,
    };

    let (_, cert) = match x509_parser::certificate::X509Certificate::from_der(leaf_der) {
        Ok(parsed) => parsed,
        Err(e) => {
            warn!(error = %e, "failed to parse leaf certificate for expiry extraction");
            return 0;
        }
    };

    let not_after = cert.validity().not_after;

    // x509-parser's ASN1Time exposes `.timestamp()` which returns the
    // Unix epoch seconds.
    let expiry_epoch = not_after.timestamp();
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    if expiry_epoch > now_epoch {
        (expiry_epoch - now_epoch) as u64
    } else {
        0
    }
}

// =============================================================================
// Certificate Rotation Manager
// =============================================================================

/// Type alias for the async reconnection callback.
///
/// The callback receives the new `TlsMaterials` and should:
/// 1. Build a new transport configuration (e.g., `rustls::ClientConfig`)
/// 2. Establish a new connection with the updated TLS config
/// 3. Drain or close the old connection gracefully
///
/// Returning `Ok(())` signals success; `Err` signals that reconnection
/// failed and the rotation manager should back off and retry on the next
/// watch event.
pub type OnNewMaterials =
    Box<dyn Fn(TlsMaterials) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

/// Drives certificate rotation from an [`IdentityProvider`]'s `watch()`
/// stream and invokes a callback on each successful rotation.
///
/// The manager:
///
/// 1. Subscribes to the provider's `watch()` stream.
/// 2. On each new `TlsMaterials` item, updates metrics and invokes the
///    user-supplied `on_new_materials` callback.
/// 3. On failure (bad cert, callback error), applies exponential backoff
///    with jitter before processing the next event.
/// 4. On success, resets the backoff.
///
/// # Cancellation
///
/// The `run` method runs until the watch stream ends or the returned
/// future is dropped (cancelled).
///
/// # Example
///
/// ```no_run
/// use ah_identity_provider::rotation::{CertRotationManager, RotationMetrics};
/// use ah_identity_provider::{FilesIdentityProvider, PeerPolicy};
/// use std::sync::Arc;
///
/// # async fn example() -> anyhow::Result<()> {
/// let provider = FilesIdentityProvider::new(
///     "/etc/certs/client.pem",
///     "/etc/certs/client-key.pem",
///     Some("/etc/certs/ca.pem".into()),
///     PeerPolicy::WebPki,
/// );
///
/// let metrics = Arc::new(RotationMetrics::new("files"));
/// let metrics_for_cb = metrics.clone();
///
/// let manager = CertRotationManager::new(
///     Box::new(provider),
///     metrics,
///     Box::new(move |materials| {
///         let _m = metrics_for_cb.clone();
///         Box::pin(async move {
///             // Build new ClientConfig and reconnect here...
///             println!("Got new materials with {} certs", materials.cert_chain.len());
///             Ok(())
///         })
///     }),
/// );
///
/// // Run until the stream ends or the task is cancelled.
/// manager.run().await;
/// # Ok(())
/// # }
/// ```
pub struct CertRotationManager {
    /// The identity provider whose watch() stream we consume.
    provider: Box<dyn IdentityProvider>,

    /// Shared metrics instance.
    metrics: Arc<RotationMetrics>,

    /// Callback invoked with new TlsMaterials on each successful rotation.
    on_new_materials: OnNewMaterials,

    /// Backoff configuration for retry on failures.
    backoff: RotationBackoff,
}

impl CertRotationManager {
    /// Create a new rotation manager.
    ///
    /// # Arguments
    ///
    /// * `provider` - The identity provider to watch.
    /// * `metrics` - Shared metrics instance for recording rotation events.
    /// * `on_new_materials` - Async callback invoked with new TLS materials.
    pub fn new(
        provider: Box<dyn IdentityProvider>,
        metrics: Arc<RotationMetrics>,
        on_new_materials: OnNewMaterials,
    ) -> Self {
        Self {
            provider,
            metrics,
            on_new_materials,
            backoff: RotationBackoff::default(),
        }
    }

    /// Create a new rotation manager with custom backoff parameters.
    pub fn with_backoff(
        provider: Box<dyn IdentityProvider>,
        metrics: Arc<RotationMetrics>,
        on_new_materials: OnNewMaterials,
        backoff: RotationBackoff,
    ) -> Self {
        Self {
            provider,
            metrics,
            on_new_materials,
            backoff,
        }
    }

    /// Run the rotation loop.
    ///
    /// Consumes items from the provider's `watch()` stream, processes them,
    /// and invokes the callback.  Runs until the stream ends or this future
    /// is cancelled.
    ///
    /// # Implementation Note
    ///
    /// The stream returned by `watch()` borrows `self.provider` immutably,
    /// so the processing logic accesses `self.metrics`, `self.backoff`, and
    /// `self.on_new_materials` as separate struct fields rather than through
    /// `&mut self` method calls.  This allows the Rust borrow checker to
    /// verify that the immutable `provider` borrow and the mutable `backoff`
    /// borrow are disjoint (split borrows on struct fields).
    pub async fn run(mut self) {
        let provider_name = self.provider.name().to_string();
        info!(
            provider = %provider_name,
            "starting certificate rotation manager"
        );

        // `stream` borrows `self.provider` immutably for its lifetime.
        // All subsequent access goes through other fields of `self`.
        let mut stream = self.provider.watch();

        while let Some(result) = stream.next().await {
            match result {
                Ok(materials) => {
                    let expiry_secs = extract_expiry_seconds(&materials);

                    info!(
                        provider = %provider_name,
                        cert_chain_len = materials.cert_chain.len(),
                        expiry_seconds = expiry_secs,
                        "received new TLS materials from watch stream"
                    );

                    // Invoke the reconnection callback.
                    match (self.on_new_materials)(materials).await {
                        Ok(()) => {
                            info!(
                                provider = %provider_name,
                                "certificate rotation completed successfully"
                            );
                            self.metrics.record_success(expiry_secs);
                            self.backoff.reset();
                        }
                        Err(e) => {
                            error!(
                                provider = %provider_name,
                                error = %e,
                                "reconnection callback failed after receiving new materials"
                            );
                            self.metrics.record_failure();
                            let delay = self.backoff.next_backoff();
                            warn!(
                                provider = %provider_name,
                                backoff_ms = delay.as_millis() as u64,
                                "backing off after callback failure"
                            );
                            tokio::time::sleep(delay).await;
                        }
                    }
                }
                Err(e) => {
                    error!(
                        provider = %provider_name,
                        error = %e,
                        "watch stream yielded an error"
                    );
                    self.metrics.record_failure();
                    let delay = self.backoff.next_backoff();
                    warn!(
                        provider = %provider_name,
                        backoff_ms = delay.as_millis() as u64,
                        "backing off after rotation stream error"
                    );
                    tokio::time::sleep(delay).await;
                }
            }
        }

        info!(
            provider = %provider_name,
            "watch stream ended; rotation manager shutting down"
        );
    }
}

/// Build a `rustls::ClientConfig` from `TlsMaterials` for use after rotation.
///
/// This is a convenience helper that downstream reconnection callbacks can
/// use.  It configures mutual TLS (client authentication) with the provided
/// certificate chain and private key.
///
/// # Errors
///
/// Returns an error if the cert chain and key are incompatible, or if rustls
/// cannot build the configuration.
pub fn build_client_config_from_materials(
    materials: &TlsMaterials,
) -> Result<rustls::ClientConfig> {
    // Ensure a default crypto provider is installed.
    // Ignore the error if one is already installed.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let config = rustls::ClientConfig::builder()
        .with_root_certificates(materials.ca_roots.clone())
        .with_client_auth_cert(materials.cert_chain.clone(), materials.key.clone_key())
        .context("failed to build rustls ClientConfig from rotated TLS materials")?;

    Ok(config)
}
