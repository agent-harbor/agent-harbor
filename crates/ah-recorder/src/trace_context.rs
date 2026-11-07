// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's hop of W3C trace context propagation (OpenTelemetry
//! export, milestone M1).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
//! Propagation Across Process Boundaries". The task executor hands the
//! recorder its session's context as `AH_TRACEPARENT`
//! (`00-<campaign trace id>-<session span id>-01`). The recorder:
//!
//! - validates it ([`SessionTrace::from_process_env`]) and re-exports only the
//!   canonical form to the processes it launches, which include the
//!   `llm-api-proxy` capture wrapper ([`SessionTrace::child_env`]);
//! - derives each native turn's context ([`SessionTrace::turn`]) — a child of
//!   the session span — which is what reaches the proxy as the internal
//!   `ah-traceparent` value ([`SessionTrace::turn_header`]) so the proxy's
//!   `gen_ai.*` span parents under the `ah.turn` span.
//!
//! Emitting the `ah.session` / `ah.turn` spans themselves is milestone M3.

pub use ah_otel::trace_context::{AH_TRACEPARENT_HEADER, TraceContext, TraceparentError};
use ah_otel::trace_context::{SpanId, TraceContext as Context};

/// One recorded session's trace context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTrace {
    session: Context,
}

impl SessionTrace {
    /// Wrap a session context.
    pub fn new(session: Context) -> Self {
        Self { session }
    }

    /// Parse a `traceparent` (and optional `tracestate`) value.
    pub fn from_traceparent(
        traceparent: &str,
        tracestate: Option<&str>,
    ) -> Result<Self, TraceparentError> {
        Context::parse(traceparent, tracestate).map(Self::new)
    }

    /// The session context from this process's `AH_TRACEPARENT`.
    ///
    /// `None` when the variable is unset or invalid; an invalid value is
    /// logged and **not** propagated, so a corrupt context never spreads to
    /// the proxy.
    pub fn from_process_env() -> Option<Self> {
        match Context::from_env()? {
            Ok(context) => Some(Self::new(context)),
            Err(error) => {
                tracing::warn!(%error, "ignoring invalid AH_TRACEPARENT");
                None
            }
        }
    }

    /// The session span's context.
    pub fn session_context(&self) -> &Context {
        &self.session
    }

    /// The environment that hands the session context to a child process
    /// (canonical `AH_TRACEPARENT`, plus `AH_TRACESTATE` when present).
    pub fn child_env(&self) -> Vec<(String, String)> {
        self.session.env_pairs()
    }

    /// The context of native turn `turn_index` (1-based), a child of the
    /// session span. Its span id is derived from the session span and the
    /// index, so a recorder that restarts mid-session names the same turn
    /// the same way.
    pub fn turn(&self, turn_index: u64) -> Context {
        Context {
            span_id: SpanId::derived("turn", &format!("{}:{turn_index}", self.session.span_id)),
            ..self.session.clone()
        }
    }

    /// The internal request header that parents the proxy's LLM spans under
    /// `turn`: `("ah-traceparent", <traceparent>)`.
    pub fn turn_header(turn: &Context) -> (&'static str, String) {
        (AH_TRACEPARENT_HEADER, turn.to_traceparent())
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: pure context arithmetic.
    use super::*;

    #[test]
    fn turns_are_children_of_the_session_and_stable() {
        let ids = ah_otel::SessionTraceIds::derive("campaign", "session");
        let trace = SessionTrace::from_traceparent(&ids.session.to_traceparent(), None).unwrap();
        assert_eq!(trace.session_context(), &ids.session);
        let first = trace.turn(1);
        assert_eq!(first.trace_id, ids.session.trace_id);
        assert_ne!(first.span_id, ids.session.span_id);
        assert_eq!(first, trace.turn(1));
        assert_ne!(first.span_id, trace.turn(2).span_id);
        let (name, value) = SessionTrace::turn_header(&first);
        assert_eq!(name, "ah-traceparent");
        assert_eq!(Context::parse(&value, None).unwrap(), first);
        assert_eq!(
            trace.child_env()[0],
            ("AH_TRACEPARENT".to_string(), ids.session.to_traceparent())
        );
        assert!(SessionTrace::from_traceparent("not-a-traceparent", None).is_err());
    }
}
