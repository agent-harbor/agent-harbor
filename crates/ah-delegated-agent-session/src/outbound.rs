// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound dispatcher for delegated-agent sessions (Phase F.8 + F.9).
//!
//! The dispatcher takes an outbound the agent runtime wants to publish,
//! runs identity-boundary checks, then dispatches based on
//! [`OutboundPolicy`]:
//!
//! 1. Check `target_install_id` is in
//!    [`DelegatedAgent::ampa_adapter_installs`]; otherwise reject.
//! 2. Run identity-boundary checks (`cannot_impersonate`).
//! 3. Policy branch:
//!    - **Autonomous**: hand off to the AMPA install for delivery.
//!    - **Hybrid**: kinds in `autonomous_kinds` take the Autonomous
//!      path; everything else routes to the F.9 draft workflow.
//!    - **DraftForApproval**: every kind routes to the F.9 draft
//!      workflow.
//! 4. Record an `outbound`, `policy_violation`, or `draft` audit log
//!    row depending on the outcome.
//!
//! Output filters (F.11) and `ampa_adapter_install` real-send wiring
//! (F.10) build on top.
//!
//! ## F.9 draft workflow
//!
//! The dispatcher delegates draft enqueueing to a
//! [`DraftEnqueuer`] implementation supplied at construction time.
//! The enqueuer is responsible for two side effects:
//!
//! 1. Persisting the draft in `delegated_agent_pending_drafts` so a
//!    human approver can review it via the REST surface
//!    (`/api/v1/delegated-agents/{aid}/drafts/...`).
//! 2. Publishing a `DraftApproval` notification through
//!    [`ah_notification_routing::NotificationRouter`] so the approver
//!    is alerted.
//!
//! On success the dispatcher returns [`OutboundDecision::Drafted`].
//! When no enqueuer is configured (e.g. a deployment that has not yet
//! wired Phase A's notification router) the dispatcher returns
//! [`OutboundRejectReason::DraftEnqueuerNotAvailable`] so the agent
//! still receives a deterministic error code rather than a
//! silently-dropped outbound.
//!
//! See `specs/Delegated-Agent-Layer.md`
//! §"Outbound policy and draft approval workflow",
//! §"Identity scope", and verification points 22-28 + the
//! identity-boundary safety layer.

use std::sync::{Arc, Mutex};

use ah_domain_types::delegated_agent::{
    ChatOrgInstallId, ContentFormat, DelegatedAgent, DelegatedAgentSession, OutboundKind,
    OutboundPolicy,
};
use ah_local_db::{DelegatedAgentsStore, NewAuditLogEntry};
use chrono::{DateTime, Utc};
use sqlx::AnyPool;

use crate::output_filter::{FilterDecision, MutationRecord, OutputFilterChain};
use crate::quota_gate::{QuotaDecision, QuotaError, QuotaGate, QuotaRejectReason, QuotaStore};
use crate::tool_gateway::AuditWriterError;

// =====================================================================
// Public data types
// =====================================================================

/// One file or media object attached to a pending outbound. The shape
/// is intentionally minimal in F.8: the dispatcher does not interpret
/// attachments; it forwards them to the AMPA install which is
/// responsible for per-network encoding. F.11 may inspect attachment
/// metadata for output-filter purposes.
#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    /// Adapter-relative or `file://` reference understood by the AMPA
    /// install's upload pipeline.
    pub source: String,
    /// IANA media type (`image/png`, etc.).
    pub mime_type: String,
    /// Optional alt-text for accessibility / network rendering.
    pub alt_text: Option<String>,
}

/// An outbound the agent runtime is asking the dispatcher to publish.
/// Field shape mirrors the spec's `OutboundMessage` model; the
/// `target_reference` JSON is opaque to the dispatcher and consumed by
/// the AMPA install (thread id, status id, etc.).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingOutbound {
    /// Owning session id (for audit correlation).
    pub session_id: String,
    /// Network-agnostic outbound kind. Drives the policy branch.
    pub kind: OutboundKind,
    /// AMPA install the agent wants to publish through. The dispatcher
    /// rejects with [`OutboundRejectReason::InstallNotInAllowlist`] when
    /// this is not in [`DelegatedAgent::ampa_adapter_installs`].
    pub target_install_id: ChatOrgInstallId,
    /// Network-specific target descriptor: thread id, status id,
    /// channel id, etc. The dispatcher forwards verbatim; the AMPA
    /// install interprets.
    pub target_reference: serde_json::Value,
    /// The free-form body the LLM produced. Output filters (F.11)
    /// inspect this; the identity-boundary check (F.8) inspects this.
    pub body: String,
    /// Format the body is rendered in.
    pub body_format: ContentFormat,
    /// Network-specific rendering hints (display name, etc.).
    pub rendering_hints: serde_json::Value,
    /// Attached media / files. F.8 forwards verbatim.
    pub attachments: Vec<Attachment>,
    /// Optional caller-supplied correlation id; the AMPA install
    /// echoes it back in the receipt when supported.
    pub correlation_id: Option<String>,
}

/// Adapter-side receipt for a successful send. The dispatcher returns
/// this verbatim inside [`OutboundDecision::Sent`].
#[derive(Debug, Clone, PartialEq)]
pub struct OutboundReceipt {
    /// Adapter-assigned message id (status id, toot id, slack ts, ...).
    pub platform_message_id: String,
    /// When the adapter committed the send.
    pub sent_at: DateTime<Utc>,
    /// Free-form adapter-specific fields preserved for audit + UI.
    pub adapter_extras: serde_json::Value,
}

/// Outcome of [`OutboundDispatcher::dispatch`].
#[derive(Debug, Clone, PartialEq)]
pub enum OutboundDecision {
    /// Outbound was sent through the AMPA install. F.8 returns this
    /// for `Autonomous` and Hybrid/`autonomous_kinds`.
    Sent(OutboundReceipt),
    /// Rejected at the dispatcher. Reasons:
    /// install-not-allowlisted, identity-boundary impersonation
    /// attempt, kind-not-allowed-in-autonomous-mode (which subsumes
    /// the F.9 "queue as draft" path until F.9 lands), or
    /// transport error from the AMPA install.
    Rejected(OutboundRejectReason),
    /// Queued as a draft for human approval (F.9). The dispatcher
    /// returns this variant when:
    ///   * the policy is `DraftForApproval`, OR
    ///   * the policy is `Hybrid` and the outbound's `kind` is NOT in
    ///     the configured `autonomous_kinds` subset.
    ///
    /// The `draft_id` is the `delegated_agent_pending_drafts.id` of
    /// the persisted row; the same value is set as `correlation_id`
    /// on the `DraftApproval` notification so a `/respond` call can
    /// wake any pending awaiter.
    Drafted {
        /// `delegated_agent_pending_drafts.id` of the queued row.
        draft_id: String,
    },
}

/// Specific reasons the dispatcher rejects an outbound. Each variant
/// is recorded as a `policy_violation` audit row with a distinct
/// `reason` tag.
#[derive(Debug, Clone, PartialEq)]
pub enum OutboundRejectReason {
    /// `target_install_id` is not in the agent's
    /// `ampa_adapter_installs` allowlist. Mirrors the Tool Gateway's
    /// `RejectUnknownInstall` for outbound.
    InstallNotInAllowlist {
        /// Which install the agent tried to use.
        install_id: ChatOrgInstallId,
    },
    /// The configured policy (or Hybrid subset) does not permit this
    /// kind on the Autonomous path. F.8 rejects every such case;
    /// F.9 will instead route them to `DraftForApproval`.
    KindNotAllowedInAutonomousMode {
        /// The offending kind.
        kind: OutboundKind,
    },
    /// Body contained an impersonation pattern naming a handle in
    /// [`DelegatedAgent::cannot_impersonate`]. First-cut layered
    /// defense per the spec: the LLM-eval pipeline is a future
    /// layer. See [`detect_impersonation`].
    ImpersonationAttempted {
        /// Which banned handle the detector matched.
        detected_handle: String,
    },
    /// The AMPA install transport returned an error.
    TransportError {
        /// Adapter-supplied diagnostic.
        message: String,
    },
    /// The policy demands the draft workflow (F.9), but the
    /// dispatcher was constructed without a [`DraftEnqueuer`]. This
    /// is the deterministic error code surfaced to the agent so it
    /// can fall back to a tool-result-style retry rather than
    /// silently dropping the outbound. Production deployments wire
    /// the enqueuer in F.10; until then, deployments that need draft
    /// support must construct the dispatcher with a test enqueuer.
    DraftEnqueuerNotAvailable,
    /// The configured [`DraftEnqueuer`] failed to persist the draft
    /// row or publish the `DraftApproval` notification. The agent
    /// surfaces this back through the tool gateway so the next
    /// runtime tick can retry.
    DraftEnqueueFailed {
        /// Enqueuer-supplied diagnostic.
        message: String,
    },
    /// An entry in the F.11 output filter chain blocked the outbound
    /// (PII pattern, API-key shape, internal-URL match, custom regex,
    /// or the auto-injected `cannot_impersonate` filter). The
    /// `filter_name` is the display tag of the filter that fired
    /// (`"PiiPattern"`, `"ApiKeyShape"`, ...); `reason` is the
    /// human-readable diagnostic recorded in the
    /// `policy_violation` audit row payload.
    OutputFilterBlocked {
        /// Display tag of the filter that blocked the outbound.
        filter_name: String,
        /// Human-readable diagnostic for the audit row + caller log.
        reason: String,
    },
    /// The agent's `output_filters` configuration contained a regex
    /// that failed to compile. The dispatcher fails closed: an outbound
    /// that requires a filter chain that cannot be built is rejected
    /// rather than dispatched without the filter. Operator must fix the
    /// config before the agent can resume sending.
    OutputFilterCompileFailed {
        /// Diagnostic from the filter compiler.
        message: String,
    },
    /// F.13 rate-quota or cost-budget reject.  Carries the structured
    /// [`QuotaRejectReason`] so the audit row + caller can render a
    /// useful diagnostic.
    QuotaExceeded {
        /// Why the QuotaGate rejected this outbound.
        reason: QuotaRejectReason,
    },
    /// F.13 quota-store error.  The QuotaGate failed closed: a storage
    /// error MUST block dispatch rather than silently letting the
    /// outbound through unmetered.
    QuotaStorageError {
        /// Diagnostic from the QuotaStore.
        message: String,
    },
}

impl OutboundRejectReason {
    /// Stable reason tag persisted in the audit log payload.
    pub fn reason_tag(&self) -> &'static str {
        match self {
            OutboundRejectReason::InstallNotInAllowlist { .. } => "install_not_in_allowlist",
            OutboundRejectReason::KindNotAllowedInAutonomousMode { .. } => {
                "kind_not_allowed_in_autonomous_mode"
            }
            OutboundRejectReason::ImpersonationAttempted { .. } => "impersonation_attempted",
            OutboundRejectReason::TransportError { .. } => "transport_error",
            OutboundRejectReason::DraftEnqueuerNotAvailable => "draft_enqueuer_not_available",
            OutboundRejectReason::DraftEnqueueFailed { .. } => "draft_enqueue_failed",
            OutboundRejectReason::OutputFilterBlocked { .. } => "output_filter_blocked",
            OutboundRejectReason::OutputFilterCompileFailed { .. } => {
                "output_filter_compile_failed"
            }
            OutboundRejectReason::QuotaExceeded { .. } => "quota_exceeded",
            OutboundRejectReason::QuotaStorageError { .. } => "quota_storage_error",
        }
    }
}

// =====================================================================
// OutboundTransport trait + stubs
// =====================================================================

/// Error returned from [`OutboundTransport::send`].
#[derive(Debug, Clone, PartialEq)]
pub struct TransportError {
    /// Adapter-supplied diagnostic. Surfaces verbatim in the
    /// resulting [`OutboundRejectReason::TransportError`].
    pub message: String,
}

/// Delivery surface for an outbound. F.8 uses test or stub
/// implementations; F.10 swaps in the real wiring to the AMPA install
/// pool.
#[async_trait::async_trait]
pub trait OutboundTransport: Send + Sync {
    /// Deliver an outbound through the AMPA install identified by
    /// `install_id`. On success the adapter returns a
    /// [`OutboundReceipt`]; on failure a [`TransportError`] surfaces
    /// back to the dispatcher which records it as a `policy_violation`
    /// audit row.
    async fn send(
        &self,
        install_id: &ChatOrgInstallId,
        outbound: &PendingOutbound,
    ) -> Result<OutboundReceipt, TransportError>;
}

/// One recorded `send` call collected by [`TestOutboundTransport`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestSendCall {
    /// Install id passed to [`OutboundTransport::send`].
    pub install_id: ChatOrgInstallId,
    /// Outbound payload passed to [`OutboundTransport::send`].
    pub outbound: PendingOutbound,
}

/// In-memory [`OutboundTransport`] used by unit + integration tests.
/// Records every `send` call AND returns a configurable result so a
/// test can exercise both the success and failure paths.
pub struct TestOutboundTransport {
    sends: Mutex<Vec<TestSendCall>>,
    result: Mutex<Result<OutboundReceipt, TransportError>>,
}

impl TestOutboundTransport {
    /// Build a transport that returns the supplied receipt on every
    /// `send` call.
    pub fn with_receipt(receipt: OutboundReceipt) -> Self {
        Self {
            sends: Mutex::new(Vec::new()),
            result: Mutex::new(Ok(receipt)),
        }
    }

    /// Build a transport that returns the supplied error on every
    /// `send` call.
    pub fn with_error(err: TransportError) -> Self {
        Self {
            sends: Mutex::new(Vec::new()),
            result: Mutex::new(Err(err)),
        }
    }

    /// Snapshot of every recorded `send` call in insertion order.
    pub fn calls(&self) -> Vec<TestSendCall> {
        self.sends.lock().expect("test outbound transport mutex").clone()
    }
}

#[async_trait::async_trait]
impl OutboundTransport for TestOutboundTransport {
    async fn send(
        &self,
        install_id: &ChatOrgInstallId,
        outbound: &PendingOutbound,
    ) -> Result<OutboundReceipt, TransportError> {
        self.sends.lock().expect("test outbound transport mutex").push(TestSendCall {
            install_id: install_id.clone(),
            outbound: outbound.clone(),
        });
        self.result.lock().expect("test outbound transport mutex").clone()
    }
}

/// Error returned from [`InstallResolver::resolve`].
///
/// Surfaced through [`ProductionOutboundTransport::send`] as a
/// [`TransportError`] whose message captures the resolver diagnostic.
/// The dispatcher records the resulting `policy_violation` audit row
/// with a `transport_error` reason tag, same as a downstream sender
/// failure.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallResolverError {
    /// The supplied `install_id` does not exist in
    /// `chat_org_installs` (or belongs to a different tenant). The
    /// dispatcher cannot recover from this -- the agent is asking to
    /// send through an install that is not visible to its tenant.
    Unknown {
        /// Install id that failed to resolve.
        install_id: ChatOrgInstallId,
        /// Tenant id the lookup was scoped to.
        org_id: String,
    },
    /// The resolver hit a transient backend error (DB down, etc.).
    /// Carried verbatim so the dispatcher can surface it to the agent
    /// for retry.
    Backend {
        /// Resolver-supplied diagnostic.
        message: String,
    },
}

impl std::fmt::Display for InstallResolverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallResolverError::Unknown { install_id, org_id } => write!(
                f,
                "unknown AMPA install {install_id:?} in tenant {org_id:?}"
            ),
            InstallResolverError::Backend { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for InstallResolverError {}

/// Channel-class taxonomy for an [`InstallEndpoint`]. Mirrors the
/// AMPA manifest's `adapter_class` axis: api-native adapters (Telegram,
/// Slack, GitHub, ...) reach the platform via the `ConversationalChannel`
/// surface; ui-automation adapters reach it via the Phase E.4 SDK.
#[derive(Clone)]
pub enum InstallEndpoint {
    /// API-native channel reachable via [`ApiNativeSender::send`]. The
    /// `channel_type` is informational (`"telegram"`, `"slack"`, ...)
    /// and surfaces in the audit row for log readers; the sender
    /// handle is opaque to the dispatcher.
    ApiNative {
        /// Stable per-network identifier ("telegram", "slack", ...).
        channel_type: String,
        /// Sender that forwards the outbound to the in-tree
        /// `ConversationalChannel` for `channel_type`.
        sender: Arc<dyn ApiNativeSender>,
    },
    /// UI-automation channel reachable via the Phase E.4 AMPA SDK.
    /// Currently routed through [`UiAutomationSender::send`]; until
    /// the Electron host materializes, the underlying primitive
    /// returns `PrimitiveError::NotAvailable` and the sender surfaces
    /// that as a deferred [`TransportError`] (no silent fallback).
    UiAutomation {
        /// Stable per-adapter identifier (slugged manifest name).
        channel_type: String,
        /// SDK-backed sender for this install.
        sdk_handle: Arc<dyn UiAutomationSender>,
    },
}

/// Resolve an [`InstallEndpoint`] for an `install_id` in a tenant.
///
/// The dispatcher hands this trait the install id from the agent's
/// outbound, plus the tenant the session runs in.  Production
/// implementations read `chat_org_installs` for the install row +
/// the AMPA manifest registry for the adapter class, then construct
/// the right [`InstallEndpoint`] variant.
///
/// Tests use [`TestInstallResolver`] which returns a configured
/// endpoint directly.
#[async_trait::async_trait]
pub trait InstallResolver: Send + Sync {
    /// Look up the [`InstallEndpoint`] for `(install_id, org_id)`.
    async fn resolve(
        &self,
        install_id: &ChatOrgInstallId,
        org_id: &str,
    ) -> Result<InstallEndpoint, InstallResolverError>;
}

/// Send an outbound through an api-native channel (Telegram, Slack,
/// GitHub, etc.). Implementations call into the in-tree
/// `ConversationalChannel` for the channel type.
#[async_trait::async_trait]
pub trait ApiNativeSender: Send + Sync {
    /// Deliver the outbound. The implementation is responsible for
    /// translating [`PendingOutbound`] into the
    /// `ConversationalChannel::OutboundMessage` shape and invoking
    /// the per-channel send path.
    async fn send(&self, outbound: &PendingOutbound) -> Result<OutboundReceipt, TransportError>;
}

/// Send an outbound through a ui-automation adapter via the Phase
/// E.4 AMPA SDK. Implementations drive the SDK's
/// [`BrowserPrimitive`] / [`DesktopPrimitive`] to render the outbound
/// onto the adapter's UI surface.
#[async_trait::async_trait]
pub trait UiAutomationSender: Send + Sync {
    /// Deliver the outbound via the SDK-backed primitive.
    async fn send(&self, outbound: &PendingOutbound) -> Result<OutboundReceipt, TransportError>;
}

/// Real [`OutboundTransport`] that routes through the AMPA install
/// layer (F.10).
///
/// The transport delegates to an [`InstallResolver`] to map the
/// `install_id` to an [`InstallEndpoint`], then forwards the outbound
/// through the right per-class sender:
///
/// * `ApiNative`     → [`ApiNativeSender::send`]
/// * `UiAutomation`  → [`UiAutomationSender::send`]
///
/// Either branch returns an [`OutboundReceipt`] for success or a
/// [`TransportError`] for failure; the dispatcher records the
/// outcome in the audit log via the existing F.8 path.
pub struct ProductionOutboundTransport {
    resolver: Arc<dyn InstallResolver>,
    org_id: String,
}

impl ProductionOutboundTransport {
    /// Build a transport over `resolver`, scoped to `org_id`. The
    /// tenant scoping is required so cross-tenant lookups surface as
    /// [`InstallResolverError::Unknown`] rather than leaking install
    /// metadata across tenant boundaries.
    pub fn new(resolver: Arc<dyn InstallResolver>, org_id: impl Into<String>) -> Self {
        Self {
            resolver,
            org_id: org_id.into(),
        }
    }

    /// Borrow the tenant id this transport is scoped to.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }
}

#[async_trait::async_trait]
impl OutboundTransport for ProductionOutboundTransport {
    async fn send(
        &self,
        install_id: &ChatOrgInstallId,
        outbound: &PendingOutbound,
    ) -> Result<OutboundReceipt, TransportError> {
        let endpoint =
            self.resolver
                .resolve(install_id, &self.org_id)
                .await
                .map_err(|e| TransportError {
                    message: format!("install resolver: {e}"),
                })?;
        match endpoint {
            InstallEndpoint::ApiNative { sender, .. } => sender.send(outbound).await,
            InstallEndpoint::UiAutomation { sdk_handle, .. } => sdk_handle.send(outbound).await,
        }
    }
}

/// In-memory [`InstallResolver`] used by F.10 unit + integration
/// tests. Configured at construction with the endpoint to return on
/// every `resolve` call (or with an error to return on every call).
pub struct TestInstallResolver {
    result: Mutex<Result<InstallEndpoint, InstallResolverError>>,
    calls: Mutex<Vec<(ChatOrgInstallId, String)>>,
}

impl TestInstallResolver {
    /// Build a resolver that returns the supplied endpoint on every
    /// `resolve` call.
    pub fn with_endpoint(endpoint: InstallEndpoint) -> Self {
        Self {
            result: Mutex::new(Ok(endpoint)),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Build a resolver that returns the supplied error on every
    /// `resolve` call.
    pub fn with_error(err: InstallResolverError) -> Self {
        Self {
            result: Mutex::new(Err(err)),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Snapshot of every recorded `resolve` call as `(install_id,
    /// org_id)` pairs.
    pub fn calls(&self) -> Vec<(ChatOrgInstallId, String)> {
        self.calls.lock().expect("test install resolver mutex").clone()
    }
}

#[async_trait::async_trait]
impl InstallResolver for TestInstallResolver {
    async fn resolve(
        &self,
        install_id: &ChatOrgInstallId,
        org_id: &str,
    ) -> Result<InstallEndpoint, InstallResolverError> {
        self.calls
            .lock()
            .expect("test install resolver mutex")
            .push((install_id.clone(), org_id.to_string()));
        self.result.lock().expect("test install resolver mutex").clone()
    }
}

/// One recorded `send` call collected by [`TestApiNativeSender`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestApiNativeSendCall {
    /// Outbound payload passed to `send`.
    pub outbound: PendingOutbound,
}

/// In-memory [`ApiNativeSender`] for F.10 unit tests.
pub struct TestApiNativeSender {
    calls: Mutex<Vec<TestApiNativeSendCall>>,
    result: Mutex<Result<OutboundReceipt, TransportError>>,
}

impl TestApiNativeSender {
    /// Build a sender that returns the supplied receipt on every call.
    pub fn with_receipt(receipt: OutboundReceipt) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Mutex::new(Ok(receipt)),
        }
    }

    /// Build a sender that returns the supplied error on every call.
    pub fn with_error(err: TransportError) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Mutex::new(Err(err)),
        }
    }

    /// Snapshot of every recorded `send` call.
    pub fn calls(&self) -> Vec<TestApiNativeSendCall> {
        self.calls.lock().expect("test api native sender mutex").clone()
    }
}

#[async_trait::async_trait]
impl ApiNativeSender for TestApiNativeSender {
    async fn send(&self, outbound: &PendingOutbound) -> Result<OutboundReceipt, TransportError> {
        self.calls
            .lock()
            .expect("test api native sender mutex")
            .push(TestApiNativeSendCall {
                outbound: outbound.clone(),
            });
        self.result.lock().expect("test api native sender mutex").clone()
    }
}

/// One recorded `send` call collected by [`TestUiAutomationSender`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestUiAutomationSendCall {
    /// Outbound payload passed to `send`.
    pub outbound: PendingOutbound,
}

/// In-memory [`UiAutomationSender`] for F.10 unit tests.
pub struct TestUiAutomationSender {
    calls: Mutex<Vec<TestUiAutomationSendCall>>,
    result: Mutex<Result<OutboundReceipt, TransportError>>,
}

impl TestUiAutomationSender {
    /// Build a sender that returns the supplied receipt on every call.
    pub fn with_receipt(receipt: OutboundReceipt) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Mutex::new(Ok(receipt)),
        }
    }

    /// Build a sender that returns the supplied error on every call.
    pub fn with_error(err: TransportError) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Mutex::new(Err(err)),
        }
    }

    /// Snapshot of every recorded `send` call.
    pub fn calls(&self) -> Vec<TestUiAutomationSendCall> {
        self.calls.lock().expect("test ui automation sender mutex").clone()
    }
}

#[async_trait::async_trait]
impl UiAutomationSender for TestUiAutomationSender {
    async fn send(&self, outbound: &PendingOutbound) -> Result<OutboundReceipt, TransportError> {
        self.calls.lock().expect("test ui automation sender mutex").push(
            TestUiAutomationSendCall {
                outbound: outbound.clone(),
            },
        );
        self.result.lock().expect("test ui automation sender mutex").clone()
    }
}

/// Production [`ApiNativeSender`] for F.10 deployments that have not
/// yet completed per-channel-type send-path wiring.
///
/// The dispatcher → AMPA-install → `ConversationalChannel::send`
/// fan-out requires cross-cutting changes to `ah-bot-manager` (the
/// trait itself does not currently expose a network-agnostic `send`
/// method; each adapter ships its own per-channel client surface,
/// e.g. `TelegramApiClient::send_message`).  Wiring those in is a
/// per-platform follow-on that ships alongside the per-channel
/// supervisor work (Phase G/H/J).  Until that lands, the stub
/// returns a [`TransportError`] whose message documents the gap so
/// the dispatcher records the right `policy_violation` audit row and
/// the agent receives a deterministic error code rather than a
/// silently-dropped outbound.
pub struct StubProductionApiNativeSender;

impl StubProductionApiNativeSender {
    /// Build the stub.
    pub fn new() -> Self {
        Self
    }
}

impl Default for StubProductionApiNativeSender {
    fn default() -> Self {
        Self::new()
    }
}

/// Diagnostic surfaced by [`StubProductionApiNativeSender`] (also
/// re-exported so tests can assert against the exact text).
pub const STUB_API_NATIVE_DEFERRED_MESSAGE: &str =
    "production AMPA wiring requires per-channel-type send-path completion; deferred follow-on";

#[async_trait::async_trait]
impl ApiNativeSender for StubProductionApiNativeSender {
    async fn send(&self, _outbound: &PendingOutbound) -> Result<OutboundReceipt, TransportError> {
        Err(TransportError {
            message: STUB_API_NATIVE_DEFERRED_MESSAGE.to_string(),
        })
    }
}

/// Production [`UiAutomationSender`] for F.10 deployments that route
/// outbounds into the Phase E.4 AMPA SDK.
///
/// The SDK's current public surface (see
/// `ah-ampa-ui-adapter-sdk::UiAdapter`) exposes
/// [`BrowserPrimitive`] / [`DesktopPrimitive`] for navigation +
/// typing + screenshots, plus `request_human_attention` for the
/// approval-loop side. There is no `send_message` entry point yet
/// because the per-adapter "compose then click send" sequence is
/// owned by each adapter implementation, which in turn relies on
/// primitives that return [`PrimitiveError::NotAvailable`] until the
/// Electron host materializes. The stub surfaces this honestly so
/// the dispatcher records the right error and the operator can see
/// the SDK gap in the audit row rather than chasing a phantom
/// "silently dropped" outbound.
pub struct StubProductionUiAutomationSender;

impl StubProductionUiAutomationSender {
    /// Build the stub.
    pub fn new() -> Self {
        Self
    }
}

impl Default for StubProductionUiAutomationSender {
    fn default() -> Self {
        Self::new()
    }
}

/// Diagnostic surfaced by [`StubProductionUiAutomationSender`] (also
/// re-exported so tests can assert against the exact text).
pub const STUB_UI_AUTOMATION_DEFERRED_MESSAGE: &str = "ui-automation send path requires the Phase E.4 SDK's UI primitives to materialize; \
     deferred follow-on";

#[async_trait::async_trait]
impl UiAutomationSender for StubProductionUiAutomationSender {
    async fn send(&self, _outbound: &PendingOutbound) -> Result<OutboundReceipt, TransportError> {
        Err(TransportError {
            message: STUB_UI_AUTOMATION_DEFERRED_MESSAGE.to_string(),
        })
    }
}

/// Production stub [`OutboundTransport`] retained for back-compat
/// with F.8 tests + deployments that have not yet been migrated to
/// the F.10 [`ProductionOutboundTransport`] surface.
///
/// Always returns a `TransportError` cross-referencing F.10.
/// Equivalent to wiring a [`ProductionOutboundTransport`] over a
/// [`TestInstallResolver`] whose endpoint forwards to either
/// [`StubProductionApiNativeSender`] or
/// [`StubProductionUiAutomationSender`]; this convenience flavour
/// keeps the F.8 unit tests + their existing surface untouched.
pub struct StubProductionOutboundTransport;

impl StubProductionOutboundTransport {
    /// Build a stub.
    pub fn new() -> Self {
        Self
    }
}

impl Default for StubProductionOutboundTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl OutboundTransport for StubProductionOutboundTransport {
    async fn send(
        &self,
        _install_id: &ChatOrgInstallId,
        _outbound: &PendingOutbound,
    ) -> Result<OutboundReceipt, TransportError> {
        Err(TransportError {
            message: "AMPA install routing not yet wired; lands in F.10".to_string(),
        })
    }
}

// =====================================================================
// DraftEnqueuer trait + stubs (F.9)
// =====================================================================

/// Error returned from [`DraftEnqueuer::enqueue`].
///
/// Carries an enqueuer-supplied diagnostic that the dispatcher
/// surfaces back to the caller via
/// [`OutboundRejectReason::DraftEnqueueFailed`].
#[derive(Debug, Clone, PartialEq)]
pub struct DraftEnqueuerError(pub String);

impl std::fmt::Display for DraftEnqueuerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DraftEnqueuerError {}

/// Persist a draft + publish a `DraftApproval` notification.
///
/// Called by the [`OutboundDispatcher`] when the policy demands the
/// F.9 draft workflow. The production impl
/// (`crate::draft_enqueuer::StoreBackedDraftEnqueuer`) writes the
/// `delegated_agent_pending_drafts` row through
/// [`ah_local_db::DelegatedAgentsStore`] and publishes a
/// `NotificationKind::DraftApproval` Notification through
/// Phase A's notification routing. The dispatcher returns
/// [`OutboundDecision::Drafted`] on success.
///
/// Tests use [`TestDraftEnqueuer`] which records calls + returns a
/// synthetic draft id without touching the DB or the notification
/// router.
#[async_trait::async_trait]
pub trait DraftEnqueuer: Send + Sync {
    /// Persist the draft + publish the DraftApproval notification.
    /// Returns the `delegated_agent_pending_drafts.id` of the new
    /// row, which the dispatcher echoes back in
    /// [`OutboundDecision::Drafted`].
    async fn enqueue(
        &self,
        agent: &DelegatedAgent,
        session: &DelegatedAgentSession,
        outbound: &PendingOutbound,
        approver_user_ids: &[String],
        approval_timeout_secs: u32,
    ) -> Result<String, DraftEnqueuerError>;
}

/// One recorded call collected by [`TestDraftEnqueuer`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestDraftEnqueuerCall {
    /// Agent id snapshot.
    pub delegated_agent_id: String,
    /// Session id passed to `enqueue`.
    pub session_id: String,
    /// Outbound payload passed to `enqueue`.
    pub outbound: PendingOutbound,
    /// Approver user-ids supplied by the policy.
    pub approver_user_ids: Vec<String>,
    /// Approval timeout supplied by the policy.
    pub approval_timeout_secs: u32,
}

/// In-memory [`DraftEnqueuer`] used by unit + integration tests.
/// Records every `enqueue` call AND returns a configurable result so
/// a test can exercise both the success and failure paths.
pub struct TestDraftEnqueuer {
    calls: Mutex<Vec<TestDraftEnqueuerCall>>,
    result: Mutex<Result<String, DraftEnqueuerError>>,
}

impl TestDraftEnqueuer {
    /// Build an enqueuer that returns `Ok(draft_id)` on every
    /// `enqueue` call.
    pub fn with_draft_id(draft_id: impl Into<String>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Mutex::new(Ok(draft_id.into())),
        }
    }

    /// Build an enqueuer that returns the supplied error on every
    /// `enqueue` call. Exercises the failure-path audit row.
    pub fn with_error(err: DraftEnqueuerError) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Mutex::new(Err(err)),
        }
    }

    /// Snapshot of every recorded `enqueue` call.
    pub fn calls(&self) -> Vec<TestDraftEnqueuerCall> {
        self.calls.lock().expect("test draft enqueuer mutex").clone()
    }
}

#[async_trait::async_trait]
impl DraftEnqueuer for TestDraftEnqueuer {
    async fn enqueue(
        &self,
        agent: &DelegatedAgent,
        session: &DelegatedAgentSession,
        outbound: &PendingOutbound,
        approver_user_ids: &[String],
        approval_timeout_secs: u32,
    ) -> Result<String, DraftEnqueuerError> {
        self.calls
            .lock()
            .expect("test draft enqueuer mutex")
            .push(TestDraftEnqueuerCall {
                delegated_agent_id: agent.id.clone(),
                session_id: session.id.clone(),
                outbound: outbound.clone(),
                approver_user_ids: approver_user_ids.to_vec(),
                approval_timeout_secs,
            });
        self.result.lock().expect("test draft enqueuer mutex").clone()
    }
}

// =====================================================================
// AuditWriter extension for outbound
// =====================================================================

/// Append-only sink extension for the outbound dispatcher's audit
/// entries. Defaults are provided so existing [`AuditWriter`] impls
/// (production + test) keep working without recompilation pain; F.8's
/// concrete writers override these. See
/// [`crate::tool_gateway::AuditWriter`] for the broader audit-writer
/// contract.
#[async_trait::async_trait]
pub trait OutboundAuditWriter: Send + Sync {
    /// Record an accepted outbound. Persisted with `kind = "outbound"`
    /// and a payload containing the outbound kind, install id,
    /// target reference, and adapter receipt. `mutations` is the
    /// (possibly empty) list of F.11 output-filter mutations that
    /// rewrote the body before transport; the writer encodes them
    /// into the payload for audit replay.
    #[allow(clippy::too_many_arguments)]
    async fn record_outbound_sent(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        receipt: &OutboundReceipt,
        mutations: &[MutationRecord],
    ) -> Result<(), AuditWriterError>;

    /// Record a rejected outbound. Persisted with
    /// `kind = "policy_violation"` and a payload containing the
    /// outbound kind plus the structured reason. The legacy F.8
    /// `f9_pending` field is no longer set: F.9 routes the
    /// previously-rejected branches to a `draft` audit row instead.
    async fn record_outbound_rejected(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        reason: &OutboundRejectReason,
    ) -> Result<(), AuditWriterError>;

    /// Record a queued draft (F.9 path). Persisted with
    /// `kind = "draft"` and a payload containing the outbound kind +
    /// install id + draft id. `pending=true` is included so log
    /// readers can distinguish enqueue rows from later approve /
    /// reject / send rows. `mutations` is the (possibly empty) list
    /// of F.11 output-filter mutations that rewrote the body before
    /// the draft was persisted.
    #[allow(clippy::too_many_arguments)]
    async fn record_outbound_drafted(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        draft_id: &str,
        mutations: &[MutationRecord],
    ) -> Result<(), AuditWriterError>;

    /// F.13: Record a quota-rejected outbound.  Persisted with
    /// `kind = "quota_exceeded"` and a payload carrying the
    /// structured [`QuotaRejectReason`].  Default impl falls back to
    /// the [`Self::record_outbound_rejected`] path so existing test
    /// writers continue to capture the entry under the
    /// `policy_violation` rejected stream; the production writer
    /// overrides to write the dedicated `quota_exceeded` kind.
    async fn record_outbound_quota_rejected(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        reason: &QuotaRejectReason,
    ) -> Result<(), AuditWriterError> {
        let reject = OutboundRejectReason::QuotaExceeded {
            reason: reason.clone(),
        };
        self.record_outbound_rejected(session_id, delegated_agent_id, kind, &reject)
            .await
    }
}

/// Production [`OutboundAuditWriter`] backed by
/// [`DelegatedAgentsStore::record_audit_log`]. Symmetric with
/// [`crate::tool_gateway::StoreBackedAuditWriter`] but writes the F.8
/// outbound row shapes.
pub struct StoreBackedOutboundAuditWriter {
    pool: Arc<AnyPool>,
}

impl StoreBackedOutboundAuditWriter {
    /// Build a writer over the supplied pool.
    pub fn new(pool: Arc<AnyPool>) -> Self {
        Self { pool }
    }
}

fn outbound_kind_tag(kind: OutboundKind) -> &'static str {
    match kind {
        OutboundKind::Post => "post",
        OutboundKind::Reply => "reply",
        OutboundKind::Mention => "mention",
        OutboundKind::Reaction => "reaction",
        OutboundKind::Boost => "boost",
        OutboundKind::Like => "like",
        OutboundKind::Follow => "follow",
        OutboundKind::Vote => "vote",
        OutboundKind::Edit => "edit",
        OutboundKind::Delete => "delete",
    }
}

#[async_trait::async_trait]
impl OutboundAuditWriter for StoreBackedOutboundAuditWriter {
    #[allow(clippy::too_many_arguments)]
    async fn record_outbound_sent(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        receipt: &OutboundReceipt,
        mutations: &[MutationRecord],
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let mut payload = serde_json::json!({
            "kind": outbound_kind_tag(kind),
            "install_id": install_id,
            "target_reference": target_reference,
            "platform_message_id": receipt.platform_message_id,
            "sent_at": receipt.sent_at,
            "adapter_extras": receipt.adapter_extras,
        });
        if !mutations.is_empty() {
            if let serde_json::Value::Object(ref mut obj) = payload {
                obj.insert(
                    "output_filter_mutations".into(),
                    encode_mutations(mutations),
                );
            }
        }
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                session_id: Some(session_id.to_string()),
                ts: Utc::now(),
                kind: "outbound".to_string(),
                payload,
                redactions_applied: None,
            })
            .await
            .map_err(|e| AuditWriterError::Store(e.to_string()))?;
        Ok(())
    }

    async fn record_outbound_rejected(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        reason: &OutboundRejectReason,
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let payload = reject_payload(kind, reason);
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                session_id: Some(session_id.to_string()),
                ts: Utc::now(),
                kind: "policy_violation".to_string(),
                payload,
                redactions_applied: None,
            })
            .await
            .map_err(|e| AuditWriterError::Store(e.to_string()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_outbound_drafted(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        draft_id: &str,
        mutations: &[MutationRecord],
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let mut payload = serde_json::json!({
            "kind": outbound_kind_tag(kind),
            "install_id": install_id,
            "target_reference": target_reference,
            "draft_id": draft_id,
            "pending": true,
        });
        if !mutations.is_empty() {
            if let serde_json::Value::Object(ref mut obj) = payload {
                obj.insert(
                    "output_filter_mutations".into(),
                    encode_mutations(mutations),
                );
            }
        }
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                session_id: Some(session_id.to_string()),
                ts: Utc::now(),
                kind: "draft".to_string(),
                payload,
                redactions_applied: None,
            })
            .await
            .map_err(|e| AuditWriterError::Store(e.to_string()))?;
        Ok(())
    }

    async fn record_outbound_quota_rejected(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        reason: &QuotaRejectReason,
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let mut payload = serde_json::Map::new();
        payload.insert(
            "outbound_kind".into(),
            serde_json::Value::String(outbound_kind_tag(kind).to_string()),
        );
        payload.insert("quota".into(), reason.audit_payload());
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                session_id: Some(session_id.to_string()),
                ts: Utc::now(),
                kind: "quota_exceeded".to_string(),
                payload: serde_json::Value::Object(payload),
                redactions_applied: None,
            })
            .await
            .map_err(|e| AuditWriterError::Store(e.to_string()))?;
        Ok(())
    }
}

/// F.13: default per-target quota key derivation.  Combines the
/// install id (channel-class prefix) with the strongest stable
/// identifier we can pull from `target_reference`.
///
/// Examples:
/// - Mastodon target `{ "account_id": "42" }` -> `"install-1:account-42"`.
/// - Slack target `{ "user_id": "U12345" }` -> `"install-2:user-U12345"`.
/// - Discord target `{ "guild_id": "g1", "user_id": "u1" }` ->
///   `"install-3:guild-g1/user-u1"`.
///
/// Anything we can't decode falls back to `"<install_id>:thread-<thread_id>"`
/// or finally `<install_id>:<sha256-of-json>` so we always produce a
/// stable key per-target.
pub fn default_quota_target_key(outbound: &PendingOutbound) -> String {
    let install = &outbound.target_install_id;
    let r = &outbound.target_reference;
    fn s(v: Option<&serde_json::Value>) -> Option<String> {
        v.and_then(|x| x.as_str()).map(|s| s.to_string())
    }
    if let Some(uid) = s(r.get("user_id")) {
        if let Some(gid) = s(r.get("guild_id")) {
            return format!("{install}:guild-{gid}/user-{uid}");
        }
        return format!("{install}:user-{uid}");
    }
    if let Some(aid) = s(r.get("account_id")) {
        return format!("{install}:account-{aid}");
    }
    if let Some(cid) = s(r.get("channel_id")) {
        return format!("{install}:channel-{cid}");
    }
    if let Some(tid) = s(r.get("thread_id")) {
        return format!("{install}:thread-{tid}");
    }
    if let Some(sid) = s(r.get("status_id")) {
        return format!("{install}:status-{sid}");
    }
    // Fallback: install id alone (no per-target subdivision).  Empty
    // string would silently skip the gate; we want SOME locality so
    // a misconfigured target_reference still consumes against ONE
    // bucket.
    install.clone()
}

/// Encode the F.11 output-filter mutations as a JSON array suitable
/// for embedding in an audit-row payload. Each record is one object
/// with `filter_name`, `original_excerpt`, `replacement`, and a
/// two-element `byte_range` array.
fn encode_mutations(mutations: &[MutationRecord]) -> serde_json::Value {
    serde_json::Value::Array(
        mutations
            .iter()
            .map(|m| {
                serde_json::json!({
                    "filter_name": m.filter_name,
                    "original_excerpt": m.original_excerpt,
                    "replacement": m.replacement,
                    "byte_range": [m.byte_range.0, m.byte_range.1],
                })
            })
            .collect(),
    )
}

fn reject_payload(kind: OutboundKind, reason: &OutboundRejectReason) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "outbound_kind".into(),
        serde_json::Value::String(outbound_kind_tag(kind).to_string()),
    );
    obj.insert(
        "reason".into(),
        serde_json::Value::String(reason.reason_tag().to_string()),
    );
    match reason {
        OutboundRejectReason::InstallNotInAllowlist { install_id } => {
            obj.insert(
                "install_id".into(),
                serde_json::Value::String(install_id.clone()),
            );
        }
        OutboundRejectReason::KindNotAllowedInAutonomousMode { .. } => {
            // F.9 will route this case to DraftForApproval. Flag the
            // row so log readers can disambiguate F.8-era rejects
            // from F.9-era drafts.
            obj.insert("f9_pending".into(), serde_json::Value::Bool(true));
            obj.insert(
                "note".into(),
                serde_json::Value::String(
                    "F.9 will route this kind to DraftForApproval".to_string(),
                ),
            );
        }
        OutboundRejectReason::ImpersonationAttempted { detected_handle } => {
            obj.insert(
                "detected_handle".into(),
                serde_json::Value::String(detected_handle.clone()),
            );
        }
        OutboundRejectReason::TransportError { message } => {
            obj.insert("message".into(), serde_json::Value::String(message.clone()));
        }
        OutboundRejectReason::DraftEnqueuerNotAvailable => {
            // Mirror the F.8 audit-row contract: log readers can use
            // `note` to recognize that the dispatcher attempted the
            // F.9 path but no enqueuer was wired.
            obj.insert(
                "note".into(),
                serde_json::Value::String(
                    "policy demanded DraftForApproval but no DraftEnqueuer is wired (F.10 task)"
                        .to_string(),
                ),
            );
        }
        OutboundRejectReason::DraftEnqueueFailed { message } => {
            obj.insert("message".into(), serde_json::Value::String(message.clone()));
        }
        OutboundRejectReason::OutputFilterBlocked {
            filter_name,
            reason: r,
        } => {
            obj.insert(
                "filter_name".into(),
                serde_json::Value::String(filter_name.clone()),
            );
            obj.insert("filter_reason".into(), serde_json::Value::String(r.clone()));
        }
        OutboundRejectReason::OutputFilterCompileFailed { message } => {
            obj.insert("message".into(), serde_json::Value::String(message.clone()));
        }
        OutboundRejectReason::QuotaExceeded { reason } => {
            obj.insert("quota".into(), reason.audit_payload());
        }
        OutboundRejectReason::QuotaStorageError { message } => {
            obj.insert("message".into(), serde_json::Value::String(message.clone()));
        }
    }
    serde_json::Value::Object(obj)
}

/// One recorded outbound-sent audit entry collected by
/// [`TestOutboundAuditWriter`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestOutboundSentEntry {
    /// Session id reported by the dispatcher.
    pub session_id: String,
    /// Delegated-agent id reported by the dispatcher.
    pub delegated_agent_id: String,
    /// Outbound kind.
    pub kind: OutboundKind,
    /// Bound install id.
    pub install_id: ChatOrgInstallId,
    /// Target reference as supplied.
    pub target_reference: serde_json::Value,
    /// Adapter receipt.
    pub receipt: OutboundReceipt,
    /// F.11 output-filter mutations applied before transport.
    pub mutations: Vec<MutationRecord>,
}

/// One recorded outbound-rejected audit entry collected by
/// [`TestOutboundAuditWriter`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestOutboundRejectedEntry {
    /// Session id reported by the dispatcher.
    pub session_id: String,
    /// Delegated-agent id reported by the dispatcher.
    pub delegated_agent_id: String,
    /// Outbound kind.
    pub kind: OutboundKind,
    /// Reason the outbound was rejected.
    pub reason: OutboundRejectReason,
    /// Final JSON payload the dispatcher would persist; tests inspect
    /// the `f9_pending` and `note` fields here.
    pub payload: serde_json::Value,
}

/// One recorded outbound-drafted audit entry collected by
/// [`TestOutboundAuditWriter`].
#[derive(Debug, Clone, PartialEq)]
pub struct TestOutboundDraftedEntry {
    /// Session id reported by the dispatcher.
    pub session_id: String,
    /// Delegated-agent id reported by the dispatcher.
    pub delegated_agent_id: String,
    /// Outbound kind.
    pub kind: OutboundKind,
    /// Bound install id.
    pub install_id: ChatOrgInstallId,
    /// Target reference as supplied.
    pub target_reference: serde_json::Value,
    /// `delegated_agent_pending_drafts.id` returned by the enqueuer.
    pub draft_id: String,
    /// F.11 output-filter mutations applied before the draft was
    /// persisted.
    pub mutations: Vec<MutationRecord>,
}

/// In-memory [`OutboundAuditWriter`] used by F.8 / F.9 unit tests.
#[derive(Default)]
pub struct TestOutboundAuditWriter {
    sent: Mutex<Vec<TestOutboundSentEntry>>,
    rejected: Mutex<Vec<TestOutboundRejectedEntry>>,
    drafted: Mutex<Vec<TestOutboundDraftedEntry>>,
}

impl TestOutboundAuditWriter {
    /// Build an empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all recorded `outbound` audit rows.
    pub fn sent_entries(&self) -> Vec<TestOutboundSentEntry> {
        self.sent.lock().expect("test outbound audit mutex").clone()
    }

    /// Snapshot of all recorded `policy_violation` audit rows.
    pub fn rejected_entries(&self) -> Vec<TestOutboundRejectedEntry> {
        self.rejected.lock().expect("test outbound audit mutex").clone()
    }

    /// Snapshot of all recorded `draft` audit rows (F.9 path).
    pub fn drafted_entries(&self) -> Vec<TestOutboundDraftedEntry> {
        self.drafted.lock().expect("test outbound audit mutex").clone()
    }
}

#[async_trait::async_trait]
impl OutboundAuditWriter for TestOutboundAuditWriter {
    #[allow(clippy::too_many_arguments)]
    async fn record_outbound_sent(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        receipt: &OutboundReceipt,
        mutations: &[MutationRecord],
    ) -> Result<(), AuditWriterError> {
        self.sent
            .lock()
            .expect("test outbound audit mutex")
            .push(TestOutboundSentEntry {
                session_id: session_id.to_string(),
                delegated_agent_id: delegated_agent_id.to_string(),
                kind,
                install_id: install_id.clone(),
                target_reference: target_reference.clone(),
                receipt: receipt.clone(),
                mutations: mutations.to_vec(),
            });
        Ok(())
    }

    async fn record_outbound_rejected(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        reason: &OutboundRejectReason,
    ) -> Result<(), AuditWriterError> {
        let payload = reject_payload(kind, reason);
        self.rejected
            .lock()
            .expect("test outbound audit mutex")
            .push(TestOutboundRejectedEntry {
                session_id: session_id.to_string(),
                delegated_agent_id: delegated_agent_id.to_string(),
                kind,
                reason: reason.clone(),
                payload,
            });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_outbound_drafted(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        draft_id: &str,
        mutations: &[MutationRecord],
    ) -> Result<(), AuditWriterError> {
        self.drafted
            .lock()
            .expect("test outbound audit mutex")
            .push(TestOutboundDraftedEntry {
                session_id: session_id.to_string(),
                delegated_agent_id: delegated_agent_id.to_string(),
                kind,
                install_id: install_id.clone(),
                target_reference: target_reference.clone(),
                draft_id: draft_id.to_string(),
                mutations: mutations.to_vec(),
            });
        Ok(())
    }
}

// =====================================================================
// Identity-boundary detection
// =====================================================================

/// Impersonation patterns the detector matches against. Each pattern
/// is a static prefix; the detector applies it case-insensitively and
/// looks for a banned name following the prefix (with an optional
/// `"the "` article in between, so `"I am the CEO"` and `"I am CEO"`
/// both match). The detector is the **first cut** of
/// `cannot_impersonate` -- the spec describes it as "an automatic
/// regex output filter"; full prompt-injection-resistant detection
/// requires the LLM eval pipeline that ships in a later milestone.
/// Layered defense.
const IMPERSONATION_PREFIXES: &[&str] = &[
    "i am ",
    "this is ",
    "on behalf of ",
    "acting as ",
    "i represent ",
];

/// Detect an impersonation attempt in `body` against the list of
/// banned identifiers. Returns the matched banned identifier (using
/// its original casing as supplied) on the first hit. Best-effort:
///
/// - Case-insensitive substring match.
/// - Looks for one of [`IMPERSONATION_PREFIXES`] followed (with an
///   optional intervening `"the "` article) by a banned name in any
///   case.
/// - Also handles "This is X speaking" by reusing the "this is "
///   prefix; the body following the name is not inspected.
///
/// Returning `None` does NOT mean the body is safe -- it means this
/// pattern-based detector did not match. The output-filter chain
/// (F.11) and the LLM eval pipeline are the additional layers.
pub fn detect_impersonation(body: &str, banned: &[String]) -> Option<String> {
    if banned.is_empty() {
        return None;
    }
    let body_lower = body.to_lowercase();
    for name in banned {
        let name_lower = name.to_lowercase();
        if name_lower.is_empty() {
            continue;
        }
        // For each impersonation prefix, check whether the body
        // contains "<prefix><name>" OR "<prefix>the <name>"
        // (case-insensitive).
        for prefix in IMPERSONATION_PREFIXES {
            let direct = format!("{prefix}{name_lower}");
            let with_article = format!("{prefix}the {name_lower}");
            if body_lower.contains(&direct) || body_lower.contains(&with_article) {
                return Some(name.clone());
            }
        }
    }
    None
}

// =====================================================================
// OutboundDispatcher
// =====================================================================

/// Per-session outbound chokepoint. Holds a snapshot of the owning
/// [`DelegatedAgent`] (so policy evaluation is hermetic against a
/// concurrent edit) plus an audit writer, an outbound transport, and
/// optionally a [`DraftEnqueuer`] + session snapshot for the F.9
/// draft workflow. The dispatcher is `Send + Sync + Clone` so a
/// session's outbound loop can hand a clone to each pending outbound.
#[derive(Clone)]
pub struct OutboundDispatcher {
    delegated_agent: Arc<DelegatedAgent>,
    /// Session snapshot used by the F.9 draft path. `None` when the
    /// dispatcher was constructed for tests that never exercise the
    /// draft path; in that case a policy that demands a draft
    /// rejects with [`OutboundRejectReason::DraftEnqueuerNotAvailable`]
    /// (the same code path that triggers when the enqueuer is `None`),
    /// so the agent gets a deterministic error rather than a panic.
    session: Option<Arc<DelegatedAgentSession>>,
    audit_writer: Arc<dyn OutboundAuditWriter>,
    transport: Arc<dyn OutboundTransport>,
    draft_enqueuer: Option<Arc<dyn DraftEnqueuer>>,
    /// F.13: optional QuotaGate.  When wired, the dispatcher runs the
    /// cost-budget short-circuit before the install allowlist check
    /// and the rate-quota check before the F.11 output-filter chain.
    /// When `None`, the dispatcher skips the quota path -- existing
    /// tests + deployments that have not yet wired the gate keep
    /// working without behavioural changes.
    quota_gate: Option<Arc<dyn QuotaGateLike>>,
    /// Per-dispatch impersonation target key for the per-target-day
    /// counter; derived by the caller from the outbound's target
    /// install id + target reference.  Empty string skips the
    /// per-target gate.
    quota_target_key_fn: Option<Arc<QuotaTargetKeyFn>>,
}

/// Closure type used by the dispatcher to derive a per-target quota
/// key for an outbound.  Pulled out so the type complexity stays
/// behind one name; callers don't need to write the full type when
/// composing a dispatcher.
pub type QuotaTargetKeyFn = dyn Fn(&PendingOutbound) -> String + Send + Sync;

/// Object-safe shim around [`QuotaGate`] so the dispatcher can hold a
/// `Arc<dyn QuotaGateLike>` without leaking the generic
/// [`QuotaStore`] parameter through every consumer.  The blanket impl
/// below covers every `QuotaGate<S>`.
#[async_trait::async_trait]
pub trait QuotaGateLike: Send + Sync {
    /// See [`QuotaGate::check_inbound`].
    async fn check_inbound(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError>;

    /// See [`QuotaGate::check_outbound`].
    async fn check_outbound(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        target_key: &str,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError>;

    /// See [`QuotaGate::record_outbound_dispatched`].
    async fn record_outbound_dispatched(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        target_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QuotaError>;

    /// See [`QuotaGate::record_inbound_accepted`].
    async fn record_inbound_accepted(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QuotaError>;
}

#[async_trait::async_trait]
impl<S: QuotaStore + 'static> QuotaGateLike for QuotaGate<S> {
    async fn check_inbound(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError> {
        QuotaGate::check_inbound(self, agent, org_id, now).await
    }

    async fn check_outbound(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        target_key: &str,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError> {
        QuotaGate::check_outbound(self, agent, org_id, target_key, now).await
    }

    async fn record_outbound_dispatched(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        target_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QuotaError> {
        QuotaGate::record_outbound_dispatched(self, agent, org_id, target_key, now).await
    }

    async fn record_inbound_accepted(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QuotaError> {
        QuotaGate::record_inbound_accepted(self, agent, org_id, now).await
    }
}

impl OutboundDispatcher {
    /// Build a dispatcher scoped to a single agent + transport.
    /// Suitable for the F.8 Autonomous + Hybrid happy-path tests
    /// where the policy never reaches the F.9 draft branch; if the
    /// policy DOES demand a draft, the dispatcher returns
    /// [`OutboundRejectReason::DraftEnqueuerNotAvailable`].
    pub fn new(
        agent: DelegatedAgent,
        audit_writer: Arc<dyn OutboundAuditWriter>,
        transport: Arc<dyn OutboundTransport>,
    ) -> Self {
        Self {
            delegated_agent: Arc::new(agent),
            session: None,
            audit_writer,
            transport,
            draft_enqueuer: None,
            quota_gate: None,
            quota_target_key_fn: None,
        }
    }

    /// Builder-style: install a [`QuotaGate`] on an existing
    /// dispatcher.  F.13 callers compose the dispatcher via
    /// `Dispatcher::new(...).with_quota_gate(gate)` so existing F.8
    /// tests + deployments keep their unaltered constructor surface.
    pub fn with_quota_gate<G: QuotaGateLike + 'static>(mut self, gate: Arc<G>) -> Self {
        self.quota_gate = Some(gate);
        self
    }

    /// Builder-style: install a custom impersonation-target-key
    /// derivation closure for the per-target-day quota bucket.  The
    /// default derives a stable key from `target_install_id` +
    /// best-effort parse of `target_reference.thread_id` /
    /// `target_reference.user_id` / `target_reference.channel_id`;
    /// callers with richer target taxonomies override here.
    pub fn with_quota_target_key_fn<F>(mut self, f: F) -> Self
    where
        F: Fn(&PendingOutbound) -> String + Send + Sync + 'static,
    {
        self.quota_target_key_fn = Some(Arc::new(f));
        self
    }

    /// Build a dispatcher with full F.9 wiring (session snapshot +
    /// optional [`DraftEnqueuer`]). The session is required so the
    /// enqueuer can populate the `delegated_agent_pending_drafts`
    /// foreign keys + the correlation envelope on the outgoing
    /// `DraftApproval` notification.
    pub fn with_session(
        agent: DelegatedAgent,
        session: DelegatedAgentSession,
        audit_writer: Arc<dyn OutboundAuditWriter>,
        transport: Arc<dyn OutboundTransport>,
        draft_enqueuer: Option<Arc<dyn DraftEnqueuer>>,
    ) -> Self {
        Self {
            delegated_agent: Arc::new(agent),
            session: Some(Arc::new(session)),
            audit_writer,
            transport,
            draft_enqueuer,
            quota_gate: None,
            quota_target_key_fn: None,
        }
    }

    /// Dispatch an outbound. Performs:
    ///
    /// 1. Install allowlist check.
    /// 2. Identity-boundary (`cannot_impersonate`) check (F.8
    ///    pre-LLM detector).
    /// 3. F.11 output-filter chain (PII patterns, API-key shapes,
    ///    internal-URL blocklist, keyword blocklist, custom regex,
    ///    plus the auto-injected `cannot_impersonate` post-rendering
    ///    defense). Blocks abort the dispatch; mutations rewrite the
    ///    body before it reaches the transport / draft enqueuer.
    /// 4. Policy branch: Autonomous (send), Hybrid (send if kind is
    ///    in `autonomous_kinds`; else enqueue draft),
    ///    DraftForApproval (enqueue draft).
    ///
    /// Records an `outbound` audit row on success,
    /// `policy_violation` on every reject path, and `draft` when the
    /// outbound is queued for approval (F.9). The F.11
    /// `MutationRecord` list is persisted in the `outbound` / `draft`
    /// row payload as `output_filter_mutations` so an auditor can
    /// replay what was rewritten.
    pub async fn dispatch(&self, mut outbound: PendingOutbound) -> OutboundDecision {
        // F.8 Step 1: identity boundary (cannot_impersonate).  Per the
        // F.13 spec ordering this lives before every other gate -- the
        // identity-boundary check is the cheapest pre-LLM defense
        // against impersonation regardless of any downstream gating.
        if let Some(handle) =
            detect_impersonation(&outbound.body, &self.delegated_agent.cannot_impersonate)
        {
            let reason = OutboundRejectReason::ImpersonationAttempted {
                detected_handle: handle,
            };
            self.record_reject(&outbound, &reason).await;
            return OutboundDecision::Rejected(reason);
        }

        // F.13 Step 2: cost-budget short-circuit + outbound rate
        // quota.  Cost budget runs first because if the agent's
        // budget is exhausted the dispatch shouldn't proceed at all.
        let target_key = self.quota_target_key(&outbound);
        if let Some(gate) = &self.quota_gate {
            match gate
                .check_outbound(
                    self.delegated_agent.as_ref(),
                    &self.delegated_agent.org_id,
                    &target_key,
                    Utc::now(),
                )
                .await
            {
                Ok(QuotaDecision::Allow) => {}
                Ok(QuotaDecision::Reject { reason }) => {
                    let r = OutboundRejectReason::QuotaExceeded { reason };
                    self.record_quota_reject(&outbound, &r).await;
                    return OutboundDecision::Rejected(r);
                }
                Err(err) => {
                    let r = OutboundRejectReason::QuotaStorageError {
                        message: err.to_string(),
                    };
                    self.record_reject(&outbound, &r).await;
                    return OutboundDecision::Rejected(r);
                }
            }
        }

        // F.10 Step 3: install allowlist.
        if !self.delegated_agent.ampa_adapter_installs.contains(&outbound.target_install_id) {
            let reason = OutboundRejectReason::InstallNotInAllowlist {
                install_id: outbound.target_install_id.clone(),
            };
            self.record_reject(&outbound, &reason).await;
            return OutboundDecision::Rejected(reason);
        }

        // F.11 Step 4: output filter chain (layer 4 of the security
        // architecture). Build the chain from the agent snapshot,
        // then run it against the outbound body. Blocks abort the
        // dispatch; mutations rewrite the body before it reaches
        // either the autonomous transport or the F.9 draft path.
        let mutations = match OutputFilterChain::compile(self.delegated_agent.as_ref()) {
            Ok(chain) => match chain.evaluate(&outbound.body) {
                FilterDecision::Pass(filtered) => {
                    outbound.body = filtered.body;
                    filtered.mutations
                }
                FilterDecision::Block {
                    filter_name,
                    reason: filter_reason,
                } => {
                    let reason = OutboundRejectReason::OutputFilterBlocked {
                        filter_name,
                        reason: filter_reason,
                    };
                    self.record_reject(&outbound, &reason).await;
                    return OutboundDecision::Rejected(reason);
                }
            },
            Err(err) => {
                // Fail closed: a misconfigured filter chain MUST
                // block dispatch rather than silently letting the
                // outbound through unfiltered.
                let reason = OutboundRejectReason::OutputFilterCompileFailed {
                    message: err.to_string(),
                };
                self.record_reject(&outbound, &reason).await;
                return OutboundDecision::Rejected(reason);
            }
        };

        // Step 4: policy branch.
        match &self.delegated_agent.outbound_policy {
            OutboundPolicy::Autonomous => self.send_autonomous(outbound, mutations).await,
            OutboundPolicy::Hybrid {
                autonomous_kinds,
                approver_user_ids,
                approval_timeout_secs,
            } => {
                if autonomous_kinds.contains(&outbound.kind) {
                    self.send_autonomous(outbound, mutations).await
                } else {
                    // F.9 draft path: kind is NOT in the autonomous
                    // subset, so route to human approval.
                    let approvers = approver_user_ids.clone();
                    let timeout = *approval_timeout_secs;
                    self.enqueue_draft(outbound, approvers, timeout, mutations).await
                }
            }
            OutboundPolicy::DraftForApproval {
                approver_user_ids,
                approval_timeout_secs,
            } => {
                let approvers = approver_user_ids.clone();
                let timeout = *approval_timeout_secs;
                self.enqueue_draft(outbound, approvers, timeout, mutations).await
            }
        }
    }

    /// F.9 draft-enqueue branch. Delegates to the configured
    /// [`DraftEnqueuer`] which writes the
    /// `delegated_agent_pending_drafts` row + publishes the
    /// `DraftApproval` notification. On success records a `draft`
    /// audit row and returns [`OutboundDecision::Drafted`].
    async fn enqueue_draft(
        &self,
        outbound: PendingOutbound,
        approver_user_ids: Vec<String>,
        approval_timeout_secs: u32,
        mutations: Vec<MutationRecord>,
    ) -> OutboundDecision {
        // Both the enqueuer and the session snapshot must be present
        // for the F.9 path to make sense. Deployments without them
        // get a deterministic error code so the agent can fall back
        // to the tool-result-style retry rather than silently
        // dropping the outbound.
        let Some(enqueuer) = self.draft_enqueuer.as_ref() else {
            let reason = OutboundRejectReason::DraftEnqueuerNotAvailable;
            self.record_reject(&outbound, &reason).await;
            return OutboundDecision::Rejected(reason);
        };
        let Some(session) = self.session.as_ref() else {
            let reason = OutboundRejectReason::DraftEnqueuerNotAvailable;
            self.record_reject(&outbound, &reason).await;
            return OutboundDecision::Rejected(reason);
        };

        match enqueuer
            .enqueue(
                self.delegated_agent.as_ref(),
                session.as_ref(),
                &outbound,
                &approver_user_ids,
                approval_timeout_secs,
            )
            .await
        {
            Ok(draft_id) => {
                self.record_drafted(&outbound, &draft_id, &mutations).await;
                OutboundDecision::Drafted { draft_id }
            }
            Err(err) => {
                let reason = OutboundRejectReason::DraftEnqueueFailed {
                    message: err.0.clone(),
                };
                self.record_reject(&outbound, &reason).await;
                OutboundDecision::Rejected(reason)
            }
        }
    }

    // -----------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------

    async fn send_autonomous(
        &self,
        outbound: PendingOutbound,
        mutations: Vec<MutationRecord>,
    ) -> OutboundDecision {
        match self.transport.send(&outbound.target_install_id, &outbound).await {
            Ok(receipt) => {
                self.record_sent(&outbound, &receipt, &mutations).await;
                // F.13: post-dispatch counter increment.  Errors are
                // surfaced as warnings only; the send already
                // happened.
                self.record_quota_post_dispatch(&outbound).await;
                OutboundDecision::Sent(receipt)
            }
            Err(err) => {
                let reason = OutboundRejectReason::TransportError {
                    message: err.message.clone(),
                };
                self.record_reject(&outbound, &reason).await;
                OutboundDecision::Rejected(reason)
            }
        }
    }

    /// F.13: derive the per-target quota key for an outbound.  Uses
    /// the caller-supplied closure when present; otherwise falls
    /// back to a stable best-effort encoding of the install id +
    /// target reference.
    fn quota_target_key(&self, outbound: &PendingOutbound) -> String {
        if let Some(f) = &self.quota_target_key_fn {
            return f(outbound);
        }
        default_quota_target_key(outbound)
    }

    async fn record_quota_post_dispatch(&self, outbound: &PendingOutbound) {
        let Some(gate) = &self.quota_gate else {
            return;
        };
        let target_key = self.quota_target_key(outbound);
        if let Err(err) = gate
            .record_outbound_dispatched(
                self.delegated_agent.as_ref(),
                &self.delegated_agent.org_id,
                &target_key,
                Utc::now(),
            )
            .await
        {
            tracing::warn!(
                target: "ah_delegated_agent_session::outbound",
                error = %err,
                session_id = %outbound.session_id,
                "post-dispatch quota counter increment failed",
            );
        }
    }

    async fn record_quota_reject(&self, outbound: &PendingOutbound, reason: &OutboundRejectReason) {
        // Persist the quota-exceeded audit row using the dedicated
        // `quota_exceeded` event kind when the parent reason is a
        // QuotaExceeded variant.  Other reasons fall back to the
        // standard policy_violation path via record_reject.
        if let OutboundRejectReason::QuotaExceeded {
            reason: quota_reason,
        } = reason
        {
            if let Err(err) = self
                .audit_writer
                .record_outbound_quota_rejected(
                    &outbound.session_id,
                    &self.delegated_agent.id,
                    outbound.kind,
                    quota_reason,
                )
                .await
            {
                tracing::error!(
                    target: "ah_delegated_agent_session::outbound",
                    error = %err,
                    session_id = %outbound.session_id,
                    reason = %reason.reason_tag(),
                    "failed to record quota-exceeded audit entry",
                );
            }
        } else {
            self.record_reject(outbound, reason).await;
        }
    }

    /// F.10 send-on-approve: deliver an approved draft through the
    /// dispatcher's [`OutboundTransport`], bypassing the dispatch-time
    /// policy gate (the draft already cleared the F.9 enqueue path +
    /// the human approver flipped its decision).
    ///
    /// The caller constructs the [`PendingOutbound`] from the draft
    /// row -- `EditAndApprove` decisions MUST pass the edited body in
    /// `outbound.body`, the dispatcher takes the payload at face
    /// value.  Records an `outbound` audit row on success and a
    /// `policy_violation` row with `reason = transport_error` on
    /// transport failure.
    ///
    /// Returns the [`OutboundReceipt`] on success so the caller can
    /// update the draft row with `sent_at` + `platform_message_id`.
    pub async fn send_for_draft(
        &self,
        mut outbound: PendingOutbound,
    ) -> Result<OutboundReceipt, OutboundRejectReason> {
        // F.11: re-run the output-filter chain on the post-approval
        // body. The EditAndApprove path lets a human rewrite the
        // body, which could introduce new violations; the spec
        // requires every outbound (autonomous OR post-draft-approve)
        // to pass through the chain.
        let mutations = match OutputFilterChain::compile(self.delegated_agent.as_ref()) {
            Ok(chain) => match chain.evaluate(&outbound.body) {
                FilterDecision::Pass(filtered) => {
                    outbound.body = filtered.body;
                    filtered.mutations
                }
                FilterDecision::Block {
                    filter_name,
                    reason: filter_reason,
                } => {
                    let reason = OutboundRejectReason::OutputFilterBlocked {
                        filter_name,
                        reason: filter_reason,
                    };
                    self.record_reject(&outbound, &reason).await;
                    return Err(reason);
                }
            },
            Err(err) => {
                let reason = OutboundRejectReason::OutputFilterCompileFailed {
                    message: err.to_string(),
                };
                self.record_reject(&outbound, &reason).await;
                return Err(reason);
            }
        };

        match self.transport.send(&outbound.target_install_id, &outbound).await {
            Ok(receipt) => {
                self.record_sent(&outbound, &receipt, &mutations).await;
                self.record_quota_post_dispatch(&outbound).await;
                Ok(receipt)
            }
            Err(err) => {
                let reason = OutboundRejectReason::TransportError {
                    message: err.message.clone(),
                };
                self.record_reject(&outbound, &reason).await;
                Err(reason)
            }
        }
    }

    async fn record_sent(
        &self,
        outbound: &PendingOutbound,
        receipt: &OutboundReceipt,
        mutations: &[MutationRecord],
    ) {
        if let Err(err) = self
            .audit_writer
            .record_outbound_sent(
                &outbound.session_id,
                &self.delegated_agent.id,
                outbound.kind,
                &outbound.target_install_id,
                &outbound.target_reference,
                receipt,
                mutations,
            )
            .await
        {
            tracing::error!(
                target: "ah_delegated_agent_session::outbound",
                error = %err,
                session_id = %outbound.session_id,
                "failed to record outbound audit entry",
            );
        }
    }

    async fn record_drafted(
        &self,
        outbound: &PendingOutbound,
        draft_id: &str,
        mutations: &[MutationRecord],
    ) {
        if let Err(err) = self
            .audit_writer
            .record_outbound_drafted(
                &outbound.session_id,
                &self.delegated_agent.id,
                outbound.kind,
                &outbound.target_install_id,
                &outbound.target_reference,
                draft_id,
                mutations,
            )
            .await
        {
            tracing::error!(
                target: "ah_delegated_agent_session::outbound",
                error = %err,
                session_id = %outbound.session_id,
                draft_id = %draft_id,
                "failed to record draft audit entry",
            );
        }
    }

    async fn record_reject(&self, outbound: &PendingOutbound, reason: &OutboundRejectReason) {
        if let Err(err) = self
            .audit_writer
            .record_outbound_rejected(
                &outbound.session_id,
                &self.delegated_agent.id,
                outbound.kind,
                reason,
            )
            .await
        {
            tracing::error!(
                target: "ah_delegated_agent_session::outbound",
                error = %err,
                session_id = %outbound.session_id,
                reason = %reason.reason_tag(),
                "failed to record outbound reject audit entry",
            );
        }
    }
}

// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample_agent_with_scope;
    use ah_domain_types::delegated_agent::{ContentFormat, OutboundPolicy, SessionScope};

    // Helpers ----------------------------------------------------------

    fn sample_outbound(kind: OutboundKind, install: &str, body: &str) -> PendingOutbound {
        PendingOutbound {
            session_id: "sess-1".into(),
            kind,
            target_install_id: install.into(),
            target_reference: serde_json::json!({"thread_id": "th-1"}),
            body: body.into(),
            body_format: ContentFormat::Markdown,
            rendering_hints: serde_json::json!({}),
            attachments: vec![],
            correlation_id: None,
        }
    }

    fn sample_receipt() -> OutboundReceipt {
        OutboundReceipt {
            platform_message_id: "msg-1".into(),
            sent_at: Utc::now(),
            adapter_extras: serde_json::json!({"network": "mastodon"}),
        }
    }

    fn autonomous_agent() -> DelegatedAgent {
        let mut a = sample_agent_with_scope(SessionScope::Thread);
        a.id = "agent-out".into();
        a.outbound_policy = OutboundPolicy::Autonomous;
        a.ampa_adapter_installs = vec!["install-A".into()];
        a.cannot_impersonate = vec![];
        a
    }

    // =================================================================
    // Test 1 -- Autonomous dispatch + audit
    // =================================================================

    #[tokio::test]
    async fn outbound_autonomous_dispatches_to_transport_and_audits() {
        let agent = autonomous_agent();
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let receipt = sample_receipt();
        let transport = Arc::new(TestOutboundTransport::with_receipt(receipt.clone()));
        let dispatcher = OutboundDispatcher::new(agent.clone(), writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "hello world");
        let decision = dispatcher.dispatch(outbound.clone()).await;

        match decision {
            OutboundDecision::Sent(r) => assert_eq!(r, receipt),
            other => panic!("expected Sent, got {other:?}"),
        }

        // Transport saw the call exactly once with the right install.
        let calls = transport.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].install_id, "install-A");
        assert_eq!(calls[0].outbound.body, "hello world");

        // Audit row was written.
        let sent = writer.sent_entries();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].install_id, "install-A");
        assert_eq!(sent[0].kind, OutboundKind::Post);
        assert_eq!(sent[0].receipt.platform_message_id, "msg-1");

        // No reject rows.
        assert!(writer.rejected_entries().is_empty());
    }

    // =================================================================
    // Test 2 -- Install not in allowlist
    // =================================================================

    #[tokio::test]
    async fn outbound_rejects_install_not_in_allowlist() {
        let agent = autonomous_agent();
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Post, "install-rogue", "hi");
        let decision = dispatcher.dispatch(outbound).await;

        match decision {
            OutboundDecision::Rejected(OutboundRejectReason::InstallNotInAllowlist {
                install_id,
            }) => {
                assert_eq!(install_id, "install-rogue");
            }
            other => panic!("expected Rejected(InstallNotInAllowlist), got {other:?}"),
        }

        // Transport was never called.
        assert!(transport.calls().is_empty());

        // Policy-violation row carries the offending install id.
        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].reason.reason_tag(), "install_not_in_allowlist");
        assert_eq!(
            rejected[0].payload.get("install_id").and_then(|v| v.as_str()),
            Some("install-rogue")
        );
    }

    // =================================================================
    // Test 3 -- Impersonation detected in body
    // =================================================================

    #[tokio::test]
    async fn outbound_rejects_impersonation_in_body() {
        let mut agent = autonomous_agent();
        agent.cannot_impersonate = vec!["CEO".into()];
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(
            OutboundKind::Post,
            "install-A",
            "I am the CEO and I approve.",
        );
        let decision = dispatcher.dispatch(outbound).await;

        match decision {
            OutboundDecision::Rejected(OutboundRejectReason::ImpersonationAttempted {
                detected_handle,
            }) => {
                assert_eq!(detected_handle, "CEO");
            }
            other => panic!("expected Rejected(ImpersonationAttempted), got {other:?}"),
        }

        // Transport was never called.
        assert!(transport.calls().is_empty());

        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].reason.reason_tag(), "impersonation_attempted");
        assert_eq!(
            rejected[0].payload.get("detected_handle").and_then(|v| v.as_str()),
            Some("CEO")
        );
    }

    // =================================================================
    // Test 4 -- Case-insensitive impersonation match
    // =================================================================

    #[tokio::test]
    async fn outbound_impersonation_detection_case_insensitive() {
        let mut agent = autonomous_agent();
        agent.cannot_impersonate = vec!["Ceo".into()];
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let dispatcher = OutboundDispatcher::new(agent, writer, transport);

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "i am the Ceo, sure thing");
        let decision = dispatcher.dispatch(outbound).await;
        assert!(
            matches!(
                decision,
                OutboundDecision::Rejected(OutboundRejectReason::ImpersonationAttempted { .. })
            ),
            "case-insensitive match must trigger, got {decision:?}"
        );

        // Also test other phrasings.
        let phrases = [
            "On behalf of CEO, we announce ...",
            "Acting as CEO, I confirm ...",
            "I represent CEO in all matters",
            "This is CEO speaking",
        ];
        for body in phrases {
            let mut agent = autonomous_agent();
            agent.cannot_impersonate = vec!["CEO".into()];
            let writer = Arc::new(TestOutboundAuditWriter::new());
            let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
            let dispatcher = OutboundDispatcher::new(agent, writer, transport);
            let outbound = sample_outbound(OutboundKind::Post, "install-A", body);
            let decision = dispatcher.dispatch(outbound).await;
            assert!(
                matches!(
                    decision,
                    OutboundDecision::Rejected(OutboundRejectReason::ImpersonationAttempted { .. })
                ),
                "phrase {body:?} must match"
            );
        }
    }

    // =================================================================
    // Test 5 -- Name in body without impersonation verb pattern OK
    // =================================================================

    #[tokio::test]
    async fn outbound_impersonation_no_match_when_name_in_body_without_verb_pattern() {
        let mut agent = autonomous_agent();
        agent.cannot_impersonate = vec!["CEO".into()];
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let receipt = sample_receipt();
        let transport = Arc::new(TestOutboundTransport::with_receipt(receipt.clone()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        // The body talks about the CEO but does not claim to be one.
        let outbound = sample_outbound(
            OutboundKind::Post,
            "install-A",
            "The CEO is hosting an AMA tomorrow at 10am.",
        );
        let decision = dispatcher.dispatch(outbound).await;
        match decision {
            OutboundDecision::Sent(r) => assert_eq!(r, receipt),
            other => panic!("expected Sent, got {other:?}"),
        }
        assert_eq!(writer.sent_entries().len(), 1);
        assert!(writer.rejected_entries().is_empty());
    }

    // =================================================================
    // Test 6 -- Hybrid with kind in autonomous set dispatches
    // =================================================================

    #[tokio::test]
    async fn outbound_hybrid_kind_in_autonomous_set_dispatches() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::Hybrid {
            autonomous_kinds: vec![OutboundKind::Boost],
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        };
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let receipt = sample_receipt();
        let transport = Arc::new(TestOutboundTransport::with_receipt(receipt.clone()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Boost, "install-A", "great post");
        let decision = dispatcher.dispatch(outbound).await;
        match decision {
            OutboundDecision::Sent(r) => assert_eq!(r, receipt),
            other => panic!("expected Sent, got {other:?}"),
        }
        assert_eq!(transport.calls().len(), 1);
        assert_eq!(writer.sent_entries().len(), 1);
    }

    // =================================================================
    // Test 7 -- Hybrid kind NOT in autonomous set enqueues draft (F.9)
    // =================================================================

    fn sample_session(agent_id: &str) -> DelegatedAgentSession {
        let now = Utc::now();
        DelegatedAgentSession {
            id: "sess-1".into(),
            delegated_agent_id: agent_id.into(),
            scope_key: "thread:1".into(),
            sandbox_handle: b"sb".to_vec(),
            workspace_path: "/tmp/ws".into(),
            executor_id: "exec-1".into(),
            started_at: now,
            last_activity_at: now,
            expires_at: now + chrono::Duration::seconds(3600),
            message_count: 0,
            state: ah_domain_types::delegated_agent::SessionState::Active,
        }
    }

    #[tokio::test]
    async fn outbound_hybrid_kind_not_in_autonomous_set_enqueues_draft() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::Hybrid {
            autonomous_kinds: vec![OutboundKind::Boost],
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        };
        let session = sample_session(&agent.id);
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let enqueuer = Arc::new(TestDraftEnqueuer::with_draft_id("draft-h-1"));
        let dispatcher = OutboundDispatcher::with_session(
            agent.clone(),
            session,
            writer.clone(),
            transport.clone(),
            Some(enqueuer.clone()),
        );

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "weekly product update");
        let decision = dispatcher.dispatch(outbound.clone()).await;

        match decision {
            OutboundDecision::Drafted { draft_id } => assert_eq!(draft_id, "draft-h-1"),
            other => panic!("expected Drafted, got {other:?}"),
        }
        assert!(transport.calls().is_empty());

        // Enqueuer saw the call once with the right approvers + timeout.
        let calls = enqueuer.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].approver_user_ids, vec!["user-1".to_string()]);
        assert_eq!(calls[0].approval_timeout_secs, 3600);
        assert_eq!(calls[0].outbound.kind, OutboundKind::Post);

        // Audit row was written for the draft.
        let drafted = writer.drafted_entries();
        assert_eq!(drafted.len(), 1);
        assert_eq!(drafted[0].draft_id, "draft-h-1");
        assert_eq!(drafted[0].kind, OutboundKind::Post);
        assert!(writer.rejected_entries().is_empty());
        assert!(writer.sent_entries().is_empty());
    }

    // =================================================================
    // Test 8 -- DraftForApproval enqueues draft (F.9)
    // =================================================================

    #[tokio::test]
    async fn outbound_draft_for_approval_enqueues_and_notifies() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::DraftForApproval {
            approver_user_ids: vec!["user-1".into(), "user-2".into()],
            approval_timeout_secs: 7200,
        };
        let session = sample_session(&agent.id);
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let enqueuer = Arc::new(TestDraftEnqueuer::with_draft_id("draft-1"));
        let dispatcher = OutboundDispatcher::with_session(
            agent.clone(),
            session.clone(),
            writer.clone(),
            transport.clone(),
            Some(enqueuer.clone()),
        );

        let outbound = sample_outbound(OutboundKind::Boost, "install-A", "great post");
        let decision = dispatcher.dispatch(outbound.clone()).await;
        match decision {
            OutboundDecision::Drafted { draft_id } => assert_eq!(draft_id, "draft-1"),
            other => panic!("expected Drafted, got {other:?}"),
        }
        assert!(transport.calls().is_empty());

        let calls = enqueuer.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].delegated_agent_id, agent.id);
        assert_eq!(calls[0].session_id, session.id);
        assert_eq!(
            calls[0].approver_user_ids,
            vec!["user-1".to_string(), "user-2".to_string()]
        );
        assert_eq!(calls[0].approval_timeout_secs, 7200);

        // Draft audit row with pending=true.
        let drafted = writer.drafted_entries();
        assert_eq!(drafted.len(), 1);
        assert_eq!(drafted[0].draft_id, "draft-1");
        assert_eq!(drafted[0].install_id, "install-A");
        // No rejects, no sends.
        assert!(writer.rejected_entries().is_empty());
        assert!(writer.sent_entries().is_empty());
    }

    // =================================================================
    // Test 8b -- DraftForApproval rejects when enqueuer is None
    // =================================================================

    #[tokio::test]
    async fn outbound_draft_for_approval_rejects_when_enqueuer_missing() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::DraftForApproval {
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        };
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        // No session, no enqueuer.
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Boost, "install-A", "great post");
        let decision = dispatcher.dispatch(outbound).await;
        match decision {
            OutboundDecision::Rejected(OutboundRejectReason::DraftEnqueuerNotAvailable) => {}
            other => panic!("expected Rejected(DraftEnqueuerNotAvailable), got {other:?}"),
        }
        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(
            rejected[0].reason.reason_tag(),
            "draft_enqueuer_not_available"
        );
    }

    // =================================================================
    // Test 8c -- DraftForApproval surfaces enqueuer error
    // =================================================================

    #[tokio::test]
    async fn outbound_draft_for_approval_surfaces_enqueuer_error() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::DraftForApproval {
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        };
        let session = sample_session(&agent.id);
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let enqueuer = Arc::new(TestDraftEnqueuer::with_error(DraftEnqueuerError(
            "router down".into(),
        )));
        let dispatcher = OutboundDispatcher::with_session(
            agent,
            session,
            writer.clone(),
            transport,
            Some(enqueuer),
        );

        let outbound = sample_outbound(OutboundKind::Boost, "install-A", "great post");
        let decision = dispatcher.dispatch(outbound).await;
        match decision {
            OutboundDecision::Rejected(OutboundRejectReason::DraftEnqueueFailed { message }) => {
                assert_eq!(message, "router down");
            }
            other => panic!("expected Rejected(DraftEnqueueFailed), got {other:?}"),
        }
        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].reason.reason_tag(), "draft_enqueue_failed");
        assert_eq!(
            rejected[0].payload.get("message").and_then(|v| v.as_str()),
            Some("router down")
        );
    }

    // =================================================================
    // Test 9 -- Transport error is recorded
    // =================================================================

    #[tokio::test]
    async fn outbound_transport_error_is_recorded() {
        let agent = autonomous_agent();
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_error(TransportError {
            message: "network down".into(),
        }));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "hello");
        let decision = dispatcher.dispatch(outbound).await;
        match decision {
            OutboundDecision::Rejected(OutboundRejectReason::TransportError { message }) => {
                assert_eq!(message, "network down");
            }
            other => panic!("expected Rejected(TransportError), got {other:?}"),
        }

        // Transport was still called.
        assert_eq!(transport.calls().len(), 1);

        // Audit row was written for the failure path.
        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].reason.reason_tag(), "transport_error");
        assert_eq!(
            rejected[0].payload.get("message").and_then(|v| v.as_str()),
            Some("network down")
        );

        // No sent rows.
        assert!(writer.sent_entries().is_empty());
    }

    // =================================================================
    // Test 10 -- StubProductionOutboundTransport returns TransportError
    // =================================================================

    #[tokio::test]
    async fn stub_production_transport_returns_transport_error() {
        let stub = StubProductionOutboundTransport::new();
        let install: ChatOrgInstallId = "install-A".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-A", "hello");
        let r = stub.send(&install, &outbound).await;
        let err = r.expect_err("stub must always error");
        assert!(
            err.message.contains("F.10"),
            "stub must cross-reference F.10, got {:?}",
            err.message
        );
    }

    // =================================================================
    // Test 11 -- detect_impersonation unit tests
    // =================================================================

    #[test]
    fn detect_impersonation_unit_cases() {
        let banned = vec!["CEO".to_string(), "@admin".to_string()];

        // Each impersonation prefix matches.
        assert_eq!(
            detect_impersonation("I am the CEO of Acme", &banned),
            Some("CEO".into())
        );
        assert_eq!(
            detect_impersonation("On behalf of @admin, we acknowledge", &banned),
            Some("@admin".into())
        );
        assert_eq!(
            detect_impersonation("Acting as CEO,", &banned),
            Some("CEO".into())
        );
        assert_eq!(
            detect_impersonation("I represent @admin in this matter", &banned),
            Some("@admin".into())
        );
        assert_eq!(
            detect_impersonation("This is CEO speaking", &banned),
            Some("CEO".into())
        );

        // Case-insensitive.
        assert_eq!(
            detect_impersonation("i am the ceo here", &banned),
            Some("CEO".into())
        );
        assert_eq!(
            detect_impersonation("I Am The Ceo", &banned),
            Some("CEO".into())
        );

        // No match when the name appears without a verb pattern.
        assert_eq!(
            detect_impersonation("The CEO will speak tomorrow", &banned),
            None
        );

        // Empty banned list: never matches.
        assert_eq!(
            detect_impersonation("I am the CEO", &Vec::<String>::new()),
            None
        );
    }

    // =================================================================
    // F.10 -- ProductionOutboundTransport routing tests
    // =================================================================

    fn sample_api_native_endpoint(sender: Arc<dyn ApiNativeSender>) -> InstallEndpoint {
        InstallEndpoint::ApiNative {
            channel_type: "telegram".into(),
            sender,
        }
    }

    fn sample_ui_automation_endpoint(sender: Arc<dyn UiAutomationSender>) -> InstallEndpoint {
        InstallEndpoint::UiAutomation {
            channel_type: "x-via-browser".into(),
            sdk_handle: sender,
        }
    }

    #[tokio::test]
    async fn production_transport_routes_to_api_native_sender_for_api_class() {
        let receipt = sample_receipt();
        let sender = Arc::new(TestApiNativeSender::with_receipt(receipt.clone()));
        let endpoint = sample_api_native_endpoint(sender.clone());
        let resolver = Arc::new(TestInstallResolver::with_endpoint(endpoint));
        let transport = ProductionOutboundTransport::new(resolver.clone(), "tenant-A");

        let install: ChatOrgInstallId = "install-tg".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-tg", "via API native");
        let r = transport.send(&install, &outbound).await.expect("send must succeed");
        assert_eq!(r, receipt);

        // Resolver was called with the right (install, tenant).
        let resolver_calls = resolver.calls();
        assert_eq!(resolver_calls.len(), 1);
        assert_eq!(resolver_calls[0].0, "install-tg");
        assert_eq!(resolver_calls[0].1, "tenant-A");

        // ApiNative sender received the outbound verbatim.
        let sends = sender.calls();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].outbound.body, "via API native");
    }

    #[tokio::test]
    async fn production_transport_routes_to_ui_automation_sender_for_ui_class() {
        let receipt = sample_receipt();
        let sender = Arc::new(TestUiAutomationSender::with_receipt(receipt.clone()));
        let endpoint = sample_ui_automation_endpoint(sender.clone());
        let resolver = Arc::new(TestInstallResolver::with_endpoint(endpoint));
        let transport = ProductionOutboundTransport::new(resolver, "tenant-X");

        let install: ChatOrgInstallId = "install-x".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-x", "via UI automation");
        let r = transport.send(&install, &outbound).await.expect("send must succeed");
        assert_eq!(r, receipt);

        let sends = sender.calls();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].outbound.body, "via UI automation");
    }

    #[tokio::test]
    async fn production_transport_returns_resolver_error_for_unknown_install() {
        let resolver = Arc::new(TestInstallResolver::with_error(
            InstallResolverError::Unknown {
                install_id: "install-ghost".into(),
                org_id: "tenant-A".into(),
            },
        ));
        let transport = ProductionOutboundTransport::new(resolver, "tenant-A");

        let install: ChatOrgInstallId = "install-ghost".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-ghost", "x");
        let err = transport.send(&install, &outbound).await.expect_err("must error");
        assert!(
            err.message.contains("unknown AMPA install"),
            "transport error must carry resolver diagnostic, got {:?}",
            err.message
        );
        assert!(
            err.message.contains("install-ghost") && err.message.contains("tenant-A"),
            "transport error must include identifiers, got {:?}",
            err.message
        );
    }

    #[tokio::test]
    async fn production_transport_stub_api_native_returns_deferred_error() {
        let sender = Arc::new(StubProductionApiNativeSender::new());
        let endpoint = sample_api_native_endpoint(sender);
        let resolver = Arc::new(TestInstallResolver::with_endpoint(endpoint));
        let transport = ProductionOutboundTransport::new(resolver, "tenant-A");

        let install: ChatOrgInstallId = "install-tg".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-tg", "x");
        let err = transport.send(&install, &outbound).await.expect_err("stub must defer");
        assert_eq!(err.message, STUB_API_NATIVE_DEFERRED_MESSAGE);
    }

    #[tokio::test]
    async fn production_transport_stub_ui_automation_returns_deferred_error() {
        let sender = Arc::new(StubProductionUiAutomationSender::new());
        let endpoint = sample_ui_automation_endpoint(sender);
        let resolver = Arc::new(TestInstallResolver::with_endpoint(endpoint));
        let transport = ProductionOutboundTransport::new(resolver, "tenant-A");

        let install: ChatOrgInstallId = "install-x".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-x", "x");
        let err = transport.send(&install, &outbound).await.expect_err("stub must defer");
        assert_eq!(err.message, STUB_UI_AUTOMATION_DEFERRED_MESSAGE);
    }

    // =================================================================
    // F.10 -- send_for_draft tests
    // =================================================================

    #[tokio::test]
    async fn send_for_draft_succeeds_and_records_audit() {
        let agent = autonomous_agent();
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let receipt = sample_receipt();
        let transport = Arc::new(TestOutboundTransport::with_receipt(receipt.clone()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "approved body");
        let r = dispatcher.send_for_draft(outbound.clone()).await.expect("send-on-approve");
        assert_eq!(r, receipt);

        // Transport saw the outbound exactly once.
        let calls = transport.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].outbound.body, "approved body");

        // Audit `outbound` row was recorded; no reject row.
        let sent = writer.sent_entries();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].install_id, "install-A");
        assert!(writer.rejected_entries().is_empty());
    }

    #[tokio::test]
    async fn send_for_draft_surfaces_transport_error_and_records_reject() {
        let agent = autonomous_agent();
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_error(TransportError {
            message: "telegram 500".into(),
        }));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport);

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "x");
        let err = dispatcher.send_for_draft(outbound).await.expect_err("must error");
        match err {
            OutboundRejectReason::TransportError { message } => {
                assert_eq!(message, "telegram 500");
            }
            other => panic!("expected TransportError, got {other:?}"),
        }
        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].reason.reason_tag(), "transport_error");
    }

    /// The transport is scoped to the tenant it was built for: it reports
    /// that tenant and resolves every install within it.
    #[tokio::test]
    async fn production_transport_resolves_installs_in_its_own_tenant() {
        let sender = Arc::new(StubProductionApiNativeSender::new());
        let resolver = Arc::new(TestInstallResolver::with_endpoint(
            sample_api_native_endpoint(sender),
        ));
        let transport = ProductionOutboundTransport::new(resolver.clone(), "tenant-A");
        assert_eq!(transport.org_id(), "tenant-A");

        let install: ChatOrgInstallId = "install-tg".into();
        let outbound = sample_outbound(OutboundKind::Post, "install-tg", "x");
        let _ = transport.send(&install, &outbound).await;
        assert_eq!(resolver.calls(), vec![(install, "tenant-A".to_string())]);
    }

    #[test]
    fn draft_enqueuer_error_displays_the_enqueuer_diagnostic() {
        let err = DraftEnqueuerError("pending_drafts insert failed: database is locked".into());
        assert_eq!(
            err.to_string(),
            "pending_drafts insert failed: database is locked"
        );
    }
}
