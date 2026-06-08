// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`ChatSessionDispatch`] trait — the abstraction boundary between
//! the [`ChatSessionSink`](crate::sinks::chat_session::ChatSessionSink)
//! and whatever in-tree machinery actually delivers an injected message
//! into a user's active manager-agent chat session.
//!
//! ## Why a trait?
//!
//! As of A.4 the only in-tree primitive that comes close to "inject a
//! message into the user's active manager-agent session" is the
//! `TaskController::inject_message(session_id, message)` API exposed by
//! the rest-server's task-controller dependency.  That API knows how to
//! drop a string into a specific session's PTY, but it has **no concept**
//! of:
//!
//!   * "which session is the user's active manager-agent session?", or
//!   * "is there even an active manager-agent session right now?".
//!
//! Stitching those two lookups together is the job of
//! [`ChatSessionDispatch`].  Production wiring lands as a separate
//! [`ProductionChatSessionDispatch`] in `crates/ah-rest-server` (when the
//! manager-agent session resolver is built out); A.4 ships a no-op
//! implementation that always reports "no active session", so the sink
//! cleanly falls through to the next sink in the route chain.  Tests use
//! `TestChatSessionDispatch` (see
//! [`chat_session_test_dispatch`](super::chat_session_test_dispatch)) to
//! assert what the sink would have done with a real session.

use crate::model::NotificationKind;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Errors returned by [`ChatSessionDispatch`] methods.
#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    /// The dispatch backend is unreachable (e.g. the rest-server is mid-
    /// shutdown).  The sink maps this to a transient sink error.
    #[error("dispatch backend unavailable: {0}")]
    Unavailable(String),
    /// The dispatch backend refused the inject (e.g. session is in a
    /// terminal state).  The sink maps this to a sink rejection.
    #[error("dispatch rejected message: {0}")]
    Rejected(String),
    /// Anything else (typically wrapped from the production resolver's
    /// underlying database / RPC error).
    #[error("internal dispatch error: {0}")]
    Internal(String),
}

/// Stable handle to a user's active manager-agent chat session.  Returned
/// by [`ChatSessionDispatch::active_session`] when one is available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSession {
    /// The agent-harbor session id (matches the value the rest-server's
    /// `TaskController::inject_message` expects).
    pub session_id: String,
    /// Tenant id the session belongs to.  Carried for downstream audit
    /// logging; the dispatch implementation is responsible for ensuring
    /// the lookup honored the tenant scope.
    pub tenant_id: String,
    /// User id the session belongs to.  Carried for symmetry with
    /// [`ChatSessionDispatch::active_session`]'s `user_id` argument.
    pub user_id: String,
}

/// Stable handle to an injected message.  Returned by
/// [`ChatSessionDispatch::inject_message`] and accepted back by
/// [`ChatSessionDispatch::retract_message`].
///
/// For the A.4 dispatchers this carries just the session + a per-message
/// sequence string; production retraction (edit-message semantics) lands
/// when the underlying manager-agent transport grows an edit API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRef {
    pub session_id: String,
    /// Opaque per-dispatch identifier.  Tests use the message id of the
    /// recorded inject; production may use the underlying PTY offset.
    pub message_id: String,
}

/// A single message about to be injected into an active session.
///
/// Carries both the rendered markdown body (already formatted per
/// `NotificationKind`) and the structured metadata so a future dispatch
/// implementation can choose between a chat-message inject and a richer
/// structured-payload inject (e.g. tool-call-style block) without losing
/// the underlying data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectedMessage {
    /// Pretty-rendered markdown body the user (or their manager agent)
    /// sees.  This is the canonical content for chat-message-style
    /// dispatch.
    pub rendered_body: String,
    /// The originating notification's kind (drives downstream rendering
    /// decisions in dispatch impls that want to surface chips / icons
    /// alongside the message body).
    pub kind: NotificationKind,
    /// The notification id (stringified UUID) so the dispatch surface can
    /// deep-link back to the inbox row.
    pub notification_id: String,
    /// The delivery id (stringified UUID) so retraction can address this
    /// specific delivery.
    pub delivery_id: String,
    /// Optional response-affordance hint: short text describing how the
    /// user should reply ("respond with approve / reject / edit", "paste
    /// the 2FA code", etc.).  Renderers prepend this below the body.
    pub response_hint: Option<String>,
}

/// The dispatch surface a [`ChatSessionSink`] consults to deliver an
/// injected message.  Tests stub this with a `TestChatSessionDispatch`;
/// production wires a `ProductionChatSessionDispatch` that walks the
/// rest-server's session store + task controller.
#[async_trait]
pub trait ChatSessionDispatch: Send + Sync {
    /// Look up the user's active manager-agent chat session, if any.
    /// Returns `Ok(None)` when the user has no active session — the
    /// sink translates this into [`crate::sink::SinkError::Unavailable`]
    /// so the router can fall through to the next sink in the chain.
    async fn active_session(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Option<ActiveSession>, DispatchError>;

    /// Inject `message` into `session`.  Returns a [`MessageRef`] that
    /// uniquely identifies the inject within the dispatch backend.
    async fn inject_message(
        &self,
        session: &ActiveSession,
        message: InjectedMessage,
    ) -> Result<MessageRef, DispatchError>;

    /// Retract / edit a previously injected message.  Best-effort: if
    /// the backend doesn't support edit-message semantics, implementors
    /// return `Ok(())` and the sink relies on the parent notification's
    /// superseded state for the UI to fade the prior message.
    async fn retract_message(&self, message_ref: &MessageRef) -> Result<(), DispatchError>;

    /// Quick health probe used by the sink's `is_available()`.  Default
    /// implementation returns `true`; production may proxy this to the
    /// underlying transport.
    async fn is_available(&self) -> bool {
        true
    }
}

// ============================================================================
// ProductionChatSessionDispatch
// ============================================================================

/// Default production dispatch.
///
/// **A.4 honesty note**: this implementation always reports
/// `Ok(None)` from [`Self::active_session`] — i.e. "no active manager-
/// agent chat session for any user".  The reason is that the rest-server
/// does not yet expose a clean "active manager-agent session for user
/// (tenant, user_id)" lookup; the closest in-tree primitive is the
/// `TaskController::inject_message(session_id, &str)` API, but it
/// requires the caller to already know the session id, which we don't.
///
/// In practice this means:
///   * Routes pointing at `SinkKind::ChatSession` will currently report
///     `Unavailable` for every delivery, and the router falls through to
///     the next sink in the chain (typically `WebUiInbox`).
///   * Integration tests for A.4 wire a `TestChatSessionDispatch` that
///     records the inject calls so the sink's behaviour can be asserted
///     without depending on a real manager-agent session.
///
/// When the rest-server grows an `ActiveManagerSessionResolver`
/// abstraction (the most natural follow-up to A.4), swap this stub for a
/// real implementation by extending [`ProductionChatSessionDispatch::new`]
/// to accept that resolver.
pub struct ProductionChatSessionDispatch {
    /// `true` when the dispatch backend should report itself available
    /// at the `is_available()` probe.  The stub backend is "available"
    /// in the sense that it doesn't error — it just always reports no
    /// active session.  Tests that want to force `false` can construct
    /// via [`Self::with_availability`].
    available: bool,
}

impl Default for ProductionChatSessionDispatch {
    fn default() -> Self {
        Self { available: true }
    }
}

impl ProductionChatSessionDispatch {
    /// Construct the default no-active-session stub.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a dispatch with a fixed availability reading.  Only
    /// useful for diagnostics.
    pub fn with_availability(available: bool) -> Self {
        Self { available }
    }
}

#[async_trait]
impl ChatSessionDispatch for ProductionChatSessionDispatch {
    async fn active_session(
        &self,
        _tenant_id: &str,
        _user_id: &str,
    ) -> Result<Option<ActiveSession>, DispatchError> {
        // Stub: no resolver yet — see the type-level docs for the
        // rationale and the planned follow-up.
        Ok(None)
    }

    async fn inject_message(
        &self,
        _session: &ActiveSession,
        _message: InjectedMessage,
    ) -> Result<MessageRef, DispatchError> {
        // Reachable only if a test injects a fake `active_session` and
        // then routes through this dispatch — which we don't do in
        // production.  Return Rejected so the sink surfaces a clear
        // error rather than silently dropping.
        Err(DispatchError::Rejected(
            "production chat-session dispatch has no resolver wired yet; \
             A.4 ships only the no-active-session stub.  Use \
             TestChatSessionDispatch for integration tests."
                .to_string(),
        ))
    }

    async fn retract_message(&self, _message_ref: &MessageRef) -> Result<(), DispatchError> {
        Ok(())
    }

    async fn is_available(&self) -> bool {
        self.available
    }
}
