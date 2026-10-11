// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider-neutral [`RuntimeAdapter`] seam.
//!
//! A runtime adapter supplies the *protocol-specific* pieces of a child's
//! lifecycle — the handshake request and its acceptance, an optional
//! cancellation notification, an optional graceful shutdown request — while
//! the host keeps every *generic* concern (launch, correlation, bounded I/O,
//! deadlines, restarts, circuits, health, process-tree cleanup). Typed payloads
//! (UI frames, Active Proxy items) belong to the adapter's crate and travel
//! through the host as opaque JSON values.
//!
//! The daemon's UI runtime (Plugin Framework X10 slice 2) and the Active Proxy
//! `ActiveProxyRuntime` (Active Proxy M3) are two implementations; neither
//! needs a second supervisor.

use serde::Serialize;
use serde_json::Value;

use crate::correlation::RequestId;
use crate::identity::{ProtocolRange, ProtocolVersion};
use crate::plan::ChildPlan;

/// A method plus optional structured params (object or array).
#[derive(Debug, Clone, PartialEq)]
pub struct OutboundCall {
    /// The method name.
    pub method: String,
    /// The params; JSON-RPC requires an object or array when present.
    pub params: Option<Value>,
}

impl OutboundCall {
    /// A call with params.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            method: method.into(),
            params: Some(params),
        }
    }

    /// A call without params.
    pub fn bare(method: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            params: None,
        }
    }
}

/// A handshake the adapter accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeAccepted {
    /// The negotiated protocol; must lie in the child's planned range.
    pub protocol: ProtocolVersion,
    /// The child's declared concurrency. The effective in-flight limit is the
    /// minimum of this and the plan's `max-in-flight`; a child can never widen
    /// it. `None` keeps the planned value.
    pub max_in_flight: Option<u32>,
}

/// Why a handshake was rejected. Payload-free so it can be reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandshakeRejection {
    /// The child negotiated a protocol outside the planned range.
    ProtocolMismatch,
    /// The child announced a different plugin identity.
    IdentityMismatch,
    /// The child claimed capabilities beyond its grant.
    CapabilityMismatch,
    /// The child declared zero concurrency.
    InvalidConcurrency,
    /// The result did not have the runtime's expected shape.
    Malformed,
    /// The child answered the handshake with an error.
    Refused,
}

/// The protocol-specific half of a child's lifecycle. Implementations must be
/// cheap and non-blocking; they are called from the child's own tasks.
pub trait RuntimeAdapter: Send + Sync + 'static {
    /// A short static runtime name for diagnostics (e.g. `ui`, `active-proxy`).
    fn runtime_name(&self) -> &'static str;

    /// The protocol versions this runtime implements. A plan is validated
    /// against this range and a host refuses a plan built for another range.
    fn supported_protocols(&self) -> ProtocolRange;

    /// The handshake request sent as the first request of every generation.
    fn handshake(&self, child: &ChildPlan) -> OutboundCall;

    /// Validate the child's handshake result.
    fn accept_handshake(
        &self,
        child: &ChildPlan,
        result: &Value,
    ) -> Result<HandshakeAccepted, HandshakeRejection>;

    /// A notification telling the child to abandon `request` (deadline or
    /// owner cancellation). `None` sends nothing.
    fn cancel_notification(&self, child: &ChildPlan, request: RequestId) -> Option<OutboundCall> {
        let _ = (child, request);
        None
    }

    /// A request asking the child to exit gracefully before forced cleanup.
    /// `None` skips straight to process-tree termination.
    fn shutdown_request(&self, child: &ChildPlan) -> Option<OutboundCall> {
        let _ = child;
        None
    }
}
