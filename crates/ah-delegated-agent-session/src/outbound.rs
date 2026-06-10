// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound dispatcher for delegated-agent sessions (Phase F.8).
//!
//! The dispatcher takes an outbound the agent runtime wants to publish,
//! runs identity-boundary checks, then dispatches based on
//! [`OutboundPolicy`]. F.8 implements the **Autonomous** branch:
//!
//! 1. Check `target_install_id` is in
//!    [`DelegatedAgent::ampa_adapter_installs`]; otherwise reject.
//! 2. Run identity-boundary checks (`cannot_impersonate`).
//! 3. Hand off to the AMPA install for delivery (stub for F.8;
//!    F.10 wires the real ampa_adapter_installs path).
//! 4. Record an outbound audit log row.
//!
//! Hybrid mode's *autonomous_kinds* subset takes the same Autonomous
//! path; every other Hybrid kind plus the entire `DraftForApproval`
//! policy reject with [`OutboundRejectReason::KindNotAllowedInAutonomousMode`]
//! and carry an explicit `f9_pending: true` note in the audit row.
//! Output filters (F.11), DraftForApproval (F.9), and
//! `ampa_adapter_install` real-send wiring (F.10) build on top.
//!
//! See `specs/Public/Delegated-Agent-Layer.md`
//! §"Outbound policy and draft approval workflow",
//! §"Identity scope", and verification points 22 + 24-26 + the
//! identity-boundary safety layer.

use std::sync::{Arc, Mutex};

use ah_domain_types::delegated_agent::{
    ChatOrgInstallId, ContentFormat, DelegatedAgent, OutboundKind, OutboundPolicy,
};
use ah_local_db::{DelegatedAgentsStore, NewAuditLogEntry};
use chrono::{DateTime, Utc};
use sqlx::AnyPool;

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
    /// Queued as a draft for human approval. **F.8 never produces
    /// this variant** -- it only appears once F.9 lands. F.8 returns
    /// [`OutboundRejectReason::KindNotAllowedInAutonomousMode`] if
    /// the kind does not satisfy Autonomous (or the Hybrid
    /// `autonomous_kinds` subset).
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

/// Production stub [`OutboundTransport`] for F.8. Always returns a
/// `TransportError` indicating the real AMPA install routing has not
/// been wired yet. The real production transport ships in F.10
/// (`ampa_adapter_installs` wiring); until then, deployment code that
/// constructs an [`OutboundDispatcher`] for production must either
/// pull a test transport in (no real network) or be gated behind a
/// feature flag.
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
    /// target reference, and adapter receipt.
    async fn record_outbound_sent(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        receipt: &OutboundReceipt,
    ) -> Result<(), AuditWriterError>;

    /// Record a rejected outbound. Persisted with
    /// `kind = "policy_violation"` and a payload containing the
    /// outbound kind plus the structured reason. Optional
    /// `f9_pending` field is set to `true` when the reason is
    /// `kind_not_allowed_in_autonomous_mode` so the eventual F.9 ↔ F.8
    /// audit-row split is unambiguous in the log.
    async fn record_outbound_rejected(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        reason: &OutboundRejectReason,
    ) -> Result<(), AuditWriterError>;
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
    async fn record_outbound_sent(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        receipt: &OutboundReceipt,
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let payload = serde_json::json!({
            "kind": outbound_kind_tag(kind),
            "install_id": install_id,
            "target_reference": target_reference,
            "platform_message_id": receipt.platform_message_id,
            "sent_at": receipt.sent_at,
            "adapter_extras": receipt.adapter_extras,
        });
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

/// In-memory [`OutboundAuditWriter`] used by F.8 unit tests.
#[derive(Default)]
pub struct TestOutboundAuditWriter {
    sent: Mutex<Vec<TestOutboundSentEntry>>,
    rejected: Mutex<Vec<TestOutboundRejectedEntry>>,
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
}

#[async_trait::async_trait]
impl OutboundAuditWriter for TestOutboundAuditWriter {
    async fn record_outbound_sent(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        kind: OutboundKind,
        install_id: &ChatOrgInstallId,
        target_reference: &serde_json::Value,
        receipt: &OutboundReceipt,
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
/// concurrent edit) plus an audit writer and an outbound transport.
/// The dispatcher is `Send + Sync + Clone` so a session's outbound
/// loop can hand a clone to each pending outbound.
#[derive(Clone)]
pub struct OutboundDispatcher {
    delegated_agent: Arc<DelegatedAgent>,
    audit_writer: Arc<dyn OutboundAuditWriter>,
    transport: Arc<dyn OutboundTransport>,
}

impl OutboundDispatcher {
    /// Build a dispatcher scoped to a single agent + transport.
    pub fn new(
        agent: DelegatedAgent,
        audit_writer: Arc<dyn OutboundAuditWriter>,
        transport: Arc<dyn OutboundTransport>,
    ) -> Self {
        Self {
            delegated_agent: Arc::new(agent),
            audit_writer,
            transport,
        }
    }

    /// Dispatch an outbound. Performs:
    ///
    /// 1. Install allowlist check.
    /// 2. Identity-boundary (`cannot_impersonate`) check.
    /// 3. Policy branch: Autonomous (send), Hybrid (send if kind is
    ///    in `autonomous_kinds`; else reject with F.9 note),
    ///    DraftForApproval (reject with F.9 note for F.8).
    ///
    /// Records an `outbound` audit row on success, `policy_violation`
    /// on every reject path. F.8 never returns
    /// [`OutboundDecision::Drafted`]; that variant ships with F.9.
    pub async fn dispatch(&self, outbound: PendingOutbound) -> OutboundDecision {
        // Step 1: install allowlist.
        if !self.delegated_agent.ampa_adapter_installs.contains(&outbound.target_install_id) {
            let reason = OutboundRejectReason::InstallNotInAllowlist {
                install_id: outbound.target_install_id.clone(),
            };
            self.record_reject(&outbound, &reason).await;
            return OutboundDecision::Rejected(reason);
        }

        // Step 2: identity boundary.
        if let Some(handle) =
            detect_impersonation(&outbound.body, &self.delegated_agent.cannot_impersonate)
        {
            let reason = OutboundRejectReason::ImpersonationAttempted {
                detected_handle: handle,
            };
            self.record_reject(&outbound, &reason).await;
            return OutboundDecision::Rejected(reason);
        }

        // Step 3: policy branch.
        match &self.delegated_agent.outbound_policy {
            OutboundPolicy::Autonomous => self.send_autonomous(outbound).await,
            OutboundPolicy::Hybrid {
                autonomous_kinds, ..
            } => {
                if autonomous_kinds.contains(&outbound.kind) {
                    self.send_autonomous(outbound).await
                } else {
                    let reason = OutboundRejectReason::KindNotAllowedInAutonomousMode {
                        kind: outbound.kind,
                    };
                    self.record_reject(&outbound, &reason).await;
                    OutboundDecision::Rejected(reason)
                }
            }
            OutboundPolicy::DraftForApproval { .. } => {
                let reason = OutboundRejectReason::KindNotAllowedInAutonomousMode {
                    kind: outbound.kind,
                };
                self.record_reject(&outbound, &reason).await;
                OutboundDecision::Rejected(reason)
            }
        }
    }

    // -----------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------

    async fn send_autonomous(&self, outbound: PendingOutbound) -> OutboundDecision {
        match self.transport.send(&outbound.target_install_id, &outbound).await {
            Ok(receipt) => {
                self.record_sent(&outbound, &receipt).await;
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

    async fn record_sent(&self, outbound: &PendingOutbound, receipt: &OutboundReceipt) {
        if let Err(err) = self
            .audit_writer
            .record_outbound_sent(
                &outbound.session_id,
                &self.delegated_agent.id,
                outbound.kind,
                &outbound.target_install_id,
                &outbound.target_reference,
                receipt,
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
    // Test 7 -- Hybrid with kind NOT in autonomous set rejects with F.9 note
    // =================================================================

    #[tokio::test]
    async fn outbound_hybrid_kind_not_in_autonomous_set_rejects_with_f9_note() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::Hybrid {
            autonomous_kinds: vec![OutboundKind::Boost],
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        };
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Post, "install-A", "weekly product update");
        let decision = dispatcher.dispatch(outbound).await;

        match decision {
            OutboundDecision::Rejected(OutboundRejectReason::KindNotAllowedInAutonomousMode {
                kind,
            }) => {
                assert_eq!(kind, OutboundKind::Post);
            }
            other => panic!("expected Rejected(KindNotAllowedInAutonomousMode), got {other:?}"),
        }
        assert!(transport.calls().is_empty());

        // Audit row carries the F.9 note.
        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(
            rejected[0].reason.reason_tag(),
            "kind_not_allowed_in_autonomous_mode"
        );
        assert_eq!(
            rejected[0].payload.get("f9_pending").and_then(|v| v.as_bool()),
            Some(true)
        );
        let note = rejected[0].payload.get("note").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            note.contains("F.9") && note.contains("DraftForApproval"),
            "note must reference F.9 + DraftForApproval; got {note:?}"
        );
    }

    // =================================================================
    // Test 8 -- DraftForApproval rejects with F.9 note in F.8
    // =================================================================

    #[tokio::test]
    async fn outbound_draft_for_approval_rejects_with_f9_note() {
        let mut agent = autonomous_agent();
        agent.outbound_policy = OutboundPolicy::DraftForApproval {
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        };
        let writer = Arc::new(TestOutboundAuditWriter::new());
        let transport = Arc::new(TestOutboundTransport::with_receipt(sample_receipt()));
        let dispatcher = OutboundDispatcher::new(agent, writer.clone(), transport.clone());

        let outbound = sample_outbound(OutboundKind::Boost, "install-A", "great post");
        let decision = dispatcher.dispatch(outbound).await;
        assert!(matches!(
            decision,
            OutboundDecision::Rejected(OutboundRejectReason::KindNotAllowedInAutonomousMode { .. })
        ));
        assert!(transport.calls().is_empty());

        let rejected = writer.rejected_entries();
        assert_eq!(rejected.len(), 1);
        assert_eq!(
            rejected[0].payload.get("f9_pending").and_then(|v| v.as_bool()),
            Some(true)
        );
        let note = rejected[0].payload.get("note").and_then(|v| v.as_str()).unwrap_or("");
        assert!(note.contains("F.9"));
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
}
