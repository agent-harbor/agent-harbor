// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry export from the proxy (milestone M1 foundation).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md`. [`ProxyTelemetry`]
//! binds a session's [`ah_otel::TelemetryEmitter`] (whose shield comes from
//! [`crate::secret_shielding::telemetry_shield`]) to the session's trace
//! context, and builds the LLM generation span both capture paths emit:
//! `proxy.rs` (explicit base URL) and `mitm.rs` (transparent TLS MITM).
//!
//! Parentage (§ "W3C Trace Context Propagation"): a request's internal
//! `ah-traceparent` header names the current `ah.turn` span when the
//! recorder supplies one; otherwise the span parents under the session
//! context the proxy was launched with (`AH_TRACEPARENT`). The agent's own
//! `traceparent` is never used as a parent — it belongs to the agent's
//! tracing, not to Agent Harbor's tree — and every trace-context header is
//! stripped before the request leaves for the provider
//! ([`ah_otel::trace_context::is_trace_context_header`]).
//!
//! M1 emits the span's identity (`gen_ai.operation.name`,
//! `gen_ai.request.model`, status) and, when `include_prompts` is set, the
//! shielded prompt and completion events; M2 adds usage, cost and wait
//! attributes.

use ah_otel::shield::{
    ATTR_COMPLETION, ATTR_PROMPT, EVENT_CONTENT_COMPLETION, EVENT_CONTENT_PROMPT,
};
use ah_otel::{Attribute, SpanKind, SpanRecord, TelemetryEmitter, TraceContext};

/// Cap on prompt content attached to a span (64 KiB, cut at a character
/// boundary), matching [`crate::secret_shielding::DEFAULT_CONTENT_TAP_LIMIT`].
pub const MAX_PROMPT_CONTENT_BYTES: usize = crate::secret_shielding::DEFAULT_CONTENT_TAP_LIMIT;

/// A proxy session's telemetry: the emitter and the session trace context.
#[derive(Debug, Clone)]
pub struct ProxyTelemetry {
    emitter: TelemetryEmitter,
    session_context: Option<TraceContext>,
}

impl ProxyTelemetry {
    /// Telemetry with an explicit session context.
    pub fn new(emitter: TelemetryEmitter, session_context: Option<TraceContext>) -> Self {
        Self {
            emitter,
            session_context,
        }
    }

    /// Telemetry whose session context is this process's `AH_TRACEPARENT`
    /// (an invalid value is logged and ignored: the spans then start their
    /// own trace rather than inherit a corrupt one).
    pub fn from_process_env(emitter: TelemetryEmitter) -> Self {
        let session_context = match TraceContext::from_env() {
            Some(Ok(context)) => Some(context),
            Some(Err(error)) => {
                tracing::warn!(%error, "ignoring invalid AH_TRACEPARENT");
                None
            }
            None => None,
        };
        Self::new(emitter, session_context)
    }

    /// The emitter.
    pub fn emitter(&self) -> &TelemetryEmitter {
        &self.emitter
    }

    /// The session context, when known.
    pub fn session_context(&self) -> Option<&TraceContext> {
        self.session_context.as_ref()
    }

    /// Whether prompt/completion content is exported.
    pub fn wants_content(&self) -> bool {
        self.emitter.policy().include_prompts
    }

    /// The parent of a request's LLM span: its valid `ah-traceparent`
    /// header, else the session context.
    pub fn parent_for<'a>(
        &self,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<TraceContext> {
        match TraceContext::from_internal_headers(headers) {
            Some(Ok(context)) => Some(context),
            Some(Err(error)) => {
                tracing::debug!(%error, "ignoring invalid ah-traceparent request header");
                self.session_context.clone()
            }
            None => self.session_context.clone(),
        }
    }

    /// Start the LLM generation span for one request: named
    /// `"{operation} {model}"` (OpenTelemetry GenAI semantic conventions,
    /// <https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-spans/>),
    /// kind `Client`, child of `parent` (a new trace when `None`).
    pub fn start_llm_span(
        &self,
        parent: Option<&TraceContext>,
        operation: &str,
        model: Option<&str>,
    ) -> SpanRecord {
        let name = match model {
            Some(model) => format!("{operation} {model}"),
            None => operation.to_string(),
        };
        let mut span = match parent {
            Some(parent) => SpanRecord::child_of(parent, name, SpanKind::Client),
            None => SpanRecord::root(name, SpanKind::Client),
        };
        span.set_attribute("gen_ai.operation.name", operation);
        if let Some(model) = model {
            span.set_attribute("gen_ai.request.model", model);
        }
        span
    }

    /// Attach the request prompt as a `gen_ai.content.prompt` event. Pass
    /// the body **after** request shielding. Dropped by the scrubber unless
    /// `include_prompts` is set.
    pub fn add_prompt(&self, span: &mut SpanRecord, shielded_request_body: &str) {
        span.add_event(
            EVENT_CONTENT_PROMPT,
            vec![Attribute::new(
                ATTR_PROMPT,
                truncate_at_char_boundary(shielded_request_body, MAX_PROMPT_CONTENT_BYTES),
            )],
        );
    }

    /// Attach the completion as a `gen_ai.content.completion` event. Pass
    /// the text a [`crate::secret_shielding::ResponseContentTap`] captured
    /// **before** rehydration.
    pub fn add_completion(&self, span: &mut SpanRecord, pre_rehydration_text: &str) {
        span.add_event(
            EVENT_CONTENT_COMPLETION,
            vec![Attribute::new(
                ATTR_COMPLETION,
                pre_rehydration_text.to_string(),
            )],
        );
    }

    /// Scrub and queue `span` (never blocks on the collector).
    pub fn emit(&self, span: SpanRecord) -> ah_otel::ScrubReport {
        self.emitter.emit(span)
    }
}

/// `text` cut to at most `max` bytes at a character boundary.
fn truncate_at_char_boundary(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}
