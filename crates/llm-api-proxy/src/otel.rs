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
//! The capture paths start the span here (identity: `gen_ai.operation.name`,
//! `gen_ai.request.model`; and, when `include_prompts` is set, the shielded
//! prompt and completion events) and complete it with
//! [`crate::metrics::export_llm_span`] (M2: response identity, usage, cost,
//! cache outcome, waits and the wait child spans).
//!
//! # Installation
//!
//! A proxy process exports only when it is handed an enabled
//! `[telemetry.otel]` table: [`ProxyTelemetry::from_process_env`] /
//! [`ProxyTelemetry::install_from_env`] read it from [`TELEMETRY_OTEL_ENV`]
//! (`AH_TELEMETRY_OTEL`, the table as JSON), which the launching process
//! exports after resolving its layered configuration — the same way
//! `AH_TRACEPARENT` reaches the proxy. Credentials stay environment
//! references (`headers_env`), resolved here from this process's environment.

use ah_otel::shield::{
    ATTR_COMPLETION, ATTR_PROMPT, EVENT_CONTENT_COMPLETION, EVENT_CONTENT_PROMPT,
};
use ah_otel::{Attribute, SpanKind, SpanRecord, TelemetryEmitter, TraceContext};

/// Cap on prompt content attached to a span (64 KiB, cut at a character
/// boundary), matching [`crate::secret_shielding::DEFAULT_CONTENT_TAP_LIMIT`].
pub const MAX_PROMPT_CONTENT_BYTES: usize = crate::secret_shielding::DEFAULT_CONTENT_TAP_LIMIT;

/// The environment variable carrying the `[telemetry.otel]` table, as JSON,
/// into a proxy process (spec § "Turnkey Vendor Presets & Configuration").
pub const TELEMETRY_OTEL_ENV: &str = "AH_TELEMETRY_OTEL";

/// Why [`ProxyTelemetry::install_from_env`] installed no exporter although
/// [`TELEMETRY_OTEL_ENV`] was set.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The variable is not a `[telemetry.otel]` table in JSON.
    #[error("{TELEMETRY_OTEL_ENV} is not a [telemetry.otel] table: {0}")]
    Parse(String),
    /// The table failed validation or names an unset variable.
    #[error(transparent)]
    Settings(#[from] ah_otel::SettingsError),
    /// The exporter could not start.
    #[error(transparent)]
    Start(#[from] ah_otel::pipeline::StartError),
}

/// A proxy session's telemetry: the emitter, the session trace context, and
/// the cost state its LLM spans are computed with.
#[derive(Debug, Clone)]
pub struct ProxyTelemetry {
    emitter: TelemetryEmitter,
    session_context: Option<TraceContext>,
    accounting: std::sync::Arc<crate::metrics::GenAiAccounting>,
    hash_account_names: bool,
}

impl ProxyTelemetry {
    /// Telemetry with an explicit session context.
    pub fn new(emitter: TelemetryEmitter, session_context: Option<TraceContext>) -> Self {
        Self {
            emitter,
            session_context,
            accounting: std::sync::Arc::new(crate::metrics::GenAiAccounting::new()),
            hash_account_names: false,
        }
    }

    /// Export `ah.proxy.credential_account` as a stable hash rather than the
    /// alias (`hash_account_names`).
    pub fn with_hash_account_names(mut self, hash: bool) -> Self {
        self.hash_account_names = hash;
        self
    }

    /// Whether account names are hashed before export.
    pub fn hash_account_names(&self) -> bool {
        self.hash_account_names
    }

    /// The price table and per-stream cache classifiers.
    pub fn accounting(&self) -> &crate::metrics::GenAiAccounting {
        &self.accounting
    }

    /// Install the exporter a `[telemetry.otel]` table describes: `Ok(None)`
    /// when it is disabled. `env` resolves the table's environment references;
    /// `shield` is the session's telemetry shield
    /// ([`crate::secret_shielding::telemetry_shield`]). The session context is
    /// `AH_TRACEPARENT` as `env` resolves it.
    pub fn from_config(
        config: &ah_config_types::telemetry::OtelConfig,
        env: impl Fn(&str) -> Option<String>,
        shield: ah_otel::TelemetryShield,
    ) -> Result<Option<Self>, InstallError> {
        config.validate().map_err(ah_otel::SettingsError::from)?;
        if !config.enabled {
            return Ok(None);
        }
        let settings = ah_otel::ExporterSettings::from_config(config, &env)?;
        let session_context = match TraceContext::from_env_lookup(&env) {
            Some(Ok(context)) => Some(context),
            Some(Err(error)) => {
                tracing::warn!(%error, "ignoring invalid AH_TRACEPARENT");
                None
            }
            None => None,
        };
        let pipeline = ah_otel::ExportPipeline::start(settings)?;
        let emitter = TelemetryEmitter::new(
            pipeline,
            shield,
            ah_otel::ContentPolicy::from_config(config),
        );
        Ok(Some(
            Self::new(emitter, session_context).with_hash_account_names(config.hash_account_names),
        ))
    }

    /// [`Self::from_config`] over the table in [`TELEMETRY_OTEL_ENV`] and
    /// this process's environment. Unset: `Ok(None)`.
    pub fn install_from_env(
        shield: ah_otel::TelemetryShield,
    ) -> Result<Option<Self>, InstallError> {
        Self::install_from_lookup(|name| std::env::var(name).ok(), shield)
    }

    /// [`Self::install_from_env`] over an explicit environment `lookup`.
    pub fn install_from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        shield: ah_otel::TelemetryShield,
    ) -> Result<Option<Self>, InstallError> {
        let Some(json) = lookup(TELEMETRY_OTEL_ENV).filter(|v| !v.trim().is_empty()) else {
            return Ok(None);
        };
        let config: ah_config_types::telemetry::OtelConfig =
            serde_json::from_str(&json).map_err(|error| InstallError::Parse(error.to_string()))?;
        Self::from_config(&config, lookup, shield)
    }

    /// [`Self::install_from_env`] for a proxy entry point: a refused table is
    /// logged and the proxy runs without export (telemetry must never stop an
    /// agent's traffic), and an installed exporter is logged with its
    /// endpoint.
    pub fn install_from_env_or_log(
        shield: ah_otel::TelemetryShield,
    ) -> Option<std::sync::Arc<Self>> {
        match Self::install_from_env(shield) {
            Ok(Some(telemetry)) => {
                tracing::info!(
                    endpoint = %telemetry.emitter.pipeline().settings().endpoint,
                    "OpenTelemetry export of LLM spans enabled"
                );
                Some(std::sync::Arc::new(telemetry))
            }
            Ok(None) => None,
            Err(error) => {
                tracing::error!(%error, "OpenTelemetry export disabled");
                None
            }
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

    /// Export everything queued now and wait up to `timeout` for the
    /// collector (`false` on timeout). For shutdown paths only; the request
    /// path never waits on the exporter.
    pub async fn flush(&self, timeout: std::time::Duration) -> bool {
        self.emitter.pipeline().flush(timeout).await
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

#[cfg(test)]
mod tests {
    //! The proxy's exporter installation from `AH_TELEMETRY_OTEL`.
    //!
    //! Mock, and why: `ah_otel::test_support::OtlpHttpReceiver`, an in-process
    //! OTLP/HTTP collector — the assertion is that a span the installed
    //! exporter emits arrives, with the credential header the table
    //! references, and no collector is reachable from tests. The environment
    //! is a lookup closure rather than the process environment, so the tests
    //! do not race on global state.
    use super::*;
    use ah_otel::test_support::{OtlpHttpReceiver, TestLog};

    fn lookup<'a>(vars: &'a [(&'a str, String)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
    }

    #[tokio::test]
    async fn an_enabled_table_installs_an_exporter_that_ships_llm_spans() {
        let mut log = TestLog::new("otel-install-from-env");
        let receiver = OtlpHttpReceiver::start().await;
        let table = serde_json::json!({
            "enabled": true,
            "endpoint": receiver.endpoint(),
            "headers_env": {"x-collector-key": "OTEL_TEST_COLLECTOR_KEY"},
            "hash_account_names": true,
            "scheduled_delay_ms": 50,
        })
        .to_string();
        let vars = [
            (TELEMETRY_OTEL_ENV, table),
            ("OTEL_TEST_COLLECTOR_KEY", "collector-secret".to_string()),
            (
                "AH_TRACEPARENT",
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
            ),
        ];
        let telemetry = ProxyTelemetry::install_from_lookup(
            lookup(&vars),
            crate::secret_shielding::telemetry_shield(None),
        )
        .unwrap()
        .expect("an enabled table installs an exporter");
        assert!(telemetry.hash_account_names());
        let session = telemetry.session_context().expect("AH_TRACEPARENT is the session").clone();
        let span = telemetry.start_llm_span(Some(&session), "chat", Some("claude-sonnet-4-5"));
        telemetry.emit(span);
        assert!(telemetry.flush(std::time::Duration::from_secs(10)).await);
        let spans = receiver.spans();
        log.record("spans", &spans);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].name, "chat claude-sonnet-4-5");
        assert_eq!(spans[0].parent_span_id, session.span_id.to_bytes().to_vec());
        let headers = receiver.trace_request_headers();
        assert_eq!(
            headers[0].get("x-collector-key").and_then(|v| v.to_str().ok()),
            Some("collector-secret")
        );
    }

    #[test]
    fn no_table_or_a_disabled_one_installs_nothing() {
        let shield = || crate::secret_shielding::telemetry_shield(None);
        assert!(ProxyTelemetry::install_from_lookup(lookup(&[]), shield()).unwrap().is_none());
        let disabled = [(TELEMETRY_OTEL_ENV, r#"{"enabled": false}"#.to_string())];
        assert!(
            ProxyTelemetry::install_from_lookup(lookup(&disabled), shield())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_refused_table_installs_nothing_and_says_why() {
        let shield = || crate::secret_shielding::telemetry_shield(None);
        // An inline credential is refused even though the table is enabled.
        let inline = [(
            TELEMETRY_OTEL_ENV,
            r#"{"enabled": true, "endpoint": "http://127.0.0.1:4318", "api_key": "sk-inline"}"#
                .to_string(),
        )];
        let error = ProxyTelemetry::install_from_lookup(lookup(&inline), shield()).unwrap_err();
        assert!(error.to_string().contains("api_key"), "{error}");
        // A referenced variable that is unset is named.
        let unset = [(
            TELEMETRY_OTEL_ENV,
            r#"{"enabled": true, "endpoint": "http://127.0.0.1:4318", "headers_env": {"x-key": "OTEL_UNSET_VAR"}}"#
                .to_string(),
        )];
        let error = ProxyTelemetry::install_from_lookup(lookup(&unset), shield()).unwrap_err();
        assert!(error.to_string().contains("OTEL_UNSET_VAR"), "{error}");
        // Not JSON at all.
        let garbage = [(TELEMETRY_OTEL_ENV, "enabled = true".to_string())];
        assert!(matches!(
            ProxyTelemetry::install_from_lookup(lookup(&garbage), shield()),
            Err(InstallError::Parse(_))
        ));
    }
}
