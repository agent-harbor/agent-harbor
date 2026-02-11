// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH bridge abstractions used by the connectivity layer.
//!
//! This crate provides a thin trait for opening SSH sessions plus implementations:
//!
//! - [`MockSshBridge`]: A mock implementation that can simulate latency, failures,
//!   and degradations without real sockets (always available).
//!
//! - [`RealSshBridge`]: A production implementation using `ah-remote-exec`'s
//!   ControlMaster infrastructure (requires `real-ssh` feature).
//!
//! # Feature Flags
//!
//! - `real-ssh`: Enables the [`RealSshBridge`] implementation with real SSH
//!   connectivity via the system SSH client and ControlMaster multiplexing.
//!
//! # Example
//!
//! ```ignore
//! use ah_ssh_bridge::{SshBridge, SshTarget, MockSshBridge, MockOutcome};
//! use ah_domain_types::TransportMethod;
//! use std::time::Duration;
//!
//! // Create a mock bridge for testing
//! let bridge = MockSshBridge::new([(
//!     TransportMethod::Direct,
//!     vec![MockOutcome::success(Duration::from_millis(50))],
//! )]);
//!
//! // Open a session
//! let target = SshTarget { host: "example.com".into(), port: 22 };
//! let mut session = bridge.open(&target, TransportMethod::Direct)?;
//!
//! // Probe the connection
//! let rtt = session.probe()?;
//! # Ok::<(), ah_ssh_bridge::SshError>(())
//! ```

// Real SSH bridge implementation (gated behind `real-ssh` feature).
#[cfg(feature = "real-ssh")]
pub mod real_ssh;

#[cfg(feature = "real-ssh")]
pub use real_ssh::{HostConfig, RealSshBridge, RealSshBridgeConfig};

use ah_domain_types::TransportMethod;
use anyhow::Result;
use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};

/// Describes an SSH target reachable by a transport method.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
}

/// High-level SSH error semantics understood by connectivity state machines.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SshErrorKind {
    #[error("unreachable")]
    Unreachable,
    #[error("timeout")]
    Timeout,
    #[error("disconnected")]
    Disconnected,
    #[error("unauthorized")]
    Unauthorized,
    #[error("protocol")]
    Protocol,
    #[error("unsupported")]
    Unsupported,
}

/// SSH error with timestamp for observability.
#[derive(Debug, Error, Clone)]
#[error("{kind}: {message}")]
pub struct SshError {
    pub kind: SshErrorKind,
    pub message: String,
    pub at: DateTime<Utc>,
}

impl SshError {
    pub fn new(kind: SshErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            at: Utc::now(),
        }
    }
}

/// Active SSH session that supports simple liveness probing.
pub trait SshSession: Send {
    /// Return the most recent RTT estimate (if available).
    fn rtt_estimate(&self) -> Option<Duration>;
    /// Perform a liveness probe; returns measured RTT.
    fn probe(&mut self) -> Result<Duration, SshError>;
    /// Optional relay endpoint string (e.g., CONNECT relay host:port).
    fn relay_hint(&self) -> Option<String> {
        None
    }
    /// Optional tunnel hook (HTTP CONNECT / SSH). Default impl returns Unsupported.
    fn open_tunnel(&mut self, _target: &SshTarget) -> Result<TunnelIo, SshError> {
        Err(SshError::new(
            SshErrorKind::Unsupported,
            "tunnel not supported by this session",
        ))
    }
}

/// Bridge that can open SSH sessions for a given transport method.
pub trait SshBridge: Send + Sync {
    fn open(
        &self,
        target: &SshTarget,
        method: TransportMethod,
    ) -> Result<Box<dyn SshSession>, SshError>;

    /// Optional CONNECT tunnel entrypoint. Default delegates to `open` and
    /// then `open_tunnel` so implementers can avoid re-implementing when
    /// sessions expose a tunnel capability.
    fn open_tunnel(
        &self,
        target: &SshTarget,
        method: TransportMethod,
    ) -> Result<TunnelIo, SshError> {
        let mut session = self.open(target, method)?;
        session.open_tunnel(target)
    }
}

/// Trait alias for tunnel-capable streams.
pub trait TunnelStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> TunnelStream for T {}

/// Simple duplex I/O type used by tunnel-capable implementations.
pub type TunnelIo = Box<dyn TunnelStream>;

/// Outcome scripting for the mock bridge.
#[derive(Debug, Clone)]
pub struct MockOutcome {
    pub rtt: Duration,
    pub failures: Vec<SshErrorKind>,
}

impl MockOutcome {
    pub fn success(rtt: Duration) -> Self {
        Self {
            rtt,
            failures: Vec::new(),
        }
    }

    pub fn with_failures(rtt: Duration, failures: Vec<SshErrorKind>) -> Self {
        Self { rtt, failures }
    }
}

/// Mock SSH bridge that returns scripted outcomes per transport method.
#[derive(Clone, Default)]
pub struct MockSshBridge {
    scripted: Arc<Mutex<ScriptedQueue>>,
}

/// Internal queue of scripted outcomes per transport.
type ScriptedQueue = Vec<(TransportMethod, VecDeque<MockOutcome>)>;

impl MockSshBridge {
    pub fn new(scripted: impl IntoIterator<Item = (TransportMethod, Vec<MockOutcome>)>) -> Self {
        Self {
            scripted: Arc::new(Mutex::new(
                scripted.into_iter().map(|(k, v)| (k, VecDeque::from(v))).collect::<Vec<_>>(),
            )),
        }
    }

    fn next_outcome(&self, method: &TransportMethod) -> Option<MockOutcome> {
        self.scripted.lock().ok().and_then(|mut vec| {
            vec.iter_mut().find(|(m, _)| m == method).and_then(|(_, q)| q.pop_front())
        })
    }
}

impl SshBridge for MockSshBridge {
    fn open(
        &self,
        _target: &SshTarget,
        method: TransportMethod,
    ) -> Result<Box<dyn SshSession>, SshError> {
        let outcome = self
            .next_outcome(&method)
            .ok_or_else(|| SshError::new(SshErrorKind::Unreachable, "no scripted outcome"))?;
        Ok(Box::new(MockSession::new(outcome)))
    }
}

struct MockSession {
    outcome: MockOutcome,
    probes: usize,
    start: Instant,
}

impl MockSession {
    fn new(outcome: MockOutcome) -> Self {
        Self {
            outcome,
            probes: 0,
            start: Instant::now(),
        }
    }
}

impl SshSession for MockSession {
    fn rtt_estimate(&self) -> Option<Duration> {
        Some(self.outcome.rtt)
    }

    fn probe(&mut self) -> Result<Duration, SshError> {
        let elapsed = self.start.elapsed();
        if let Some(kind) = self.outcome.failures.get(self.probes).cloned() {
            self.probes += 1;
            return Err(SshError::new(kind, "mock probe failure"));
        }
        self.probes += 1;
        Ok(self.outcome.rtt + elapsed.min(Duration::from_millis(1)))
    }
}
