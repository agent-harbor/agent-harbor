// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The export self-test: a synthetic campaign trace carrying a canary secret,
//! sent through the secret shield and a dedicated exporter, then checked for
//! collector acceptance and canary replacement.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "CLI Diagnostic
//! Surface" (`ah telemetry test-export`, milestone M4) and § "REST and WebUI
//! Diagnostic Surface" (`POST /api/v1/telemetry/otel/test-export`, milestone
//! M5). Both callers run exactly [`test_export`]; only the component their
//! exporter reports status as differs.
//!
//! The outcome carries counters, the endpoint (validated to carry no
//! user-info), the preset and the trace id: never a header, a credential or
//! the canary itself.

use std::sync::Arc;
use std::time::Duration;

use ah_config_types::telemetry::OtelConfig;
use serde::Serialize;

use crate::launch::InstallError;
use crate::semconv::{LLM_COST_USD, TOKEN_USAGE};
use crate::shield::{ATTR_PROMPT, EVENT_CONTENT_PROMPT, REDACTED, ShieldInitError};
use crate::{
    Attribute, ContentPolicy, KnownValueScanner, SessionTraceIds, SpanKind, SpanRecord,
    TelemetryEmitter, TelemetryShield, TraceContext,
};

/// Spans in the synthetic trace (`ah.campaign`, `ah.session`, the LLM span).
pub const SYNTHETIC_SPANS: u64 = 3;

/// The model the synthetic LLM span names: Agent Harbor's own Anthropic API
/// model, from the one module that holds built-in model names
/// (`ah_domain_types::model_defaults`, `specs/Model-Selection.md`), so a
/// model change never leaves a stale name behind here. The span stands for a
/// call Agent Harbor makes itself; which model it names does not matter to
/// the self-test, which checks export and redaction.
pub const SYNTHETIC_MODEL: &str = ah_domain_types::model_defaults::ANTHROPIC;

/// The prefix of every canary: a GitHub-token shape the shared credential
/// detectors also recognise, so a scanner that misses the known value still
/// has a second chance.
pub const CANARY_PREFIX: &str = "ghp_ahcanary";

/// The random part of a canary, in bytes (hex-encoded, two characters each).
/// With the eight characters of `ahcanary` it makes the exactly 36
/// alphanumeric characters a classic GitHub token carries after `ghp_`
/// (<https://github.blog/engineering/platform-security/behind-githubs-new-authentication-token-formats/>),
/// which is what the shared GitHub-token signature
/// (`ah_credentials::secret_patterns`, `ghp_[0-9A-Za-z]{36}` between word
/// boundaries) matches. A longer canary is no GitHub token to it and is
/// caught only when its random hex happens to clear the entropy heuristic.
const CANARY_RANDOM_BYTES: usize = 14;

/// A fresh canary secret, shaped like a GitHub token: unique per run, so its
/// bytes can be searched for at a collector.
pub fn canary_secret() -> String {
    format!(
        "{CANARY_PREFIX}{}",
        hex::encode(rand::random::<[u8; CANARY_RANDOM_BYTES]>())
    )
}

/// The result of an export self-test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestExportOutcome {
    /// The collector endpoint.
    pub endpoint: String,
    /// The preset.
    pub preset: String,
    /// Spans the collector accepted (2xx / gRPC OK).
    pub exported_spans: u64,
    /// Metric points the collector accepted.
    pub exported_metric_points: u64,
    /// Items the exporter dropped (refused, timed out).
    pub dropped_items: u64,
    /// Canary occurrences the shield replaced before the span was queued.
    pub canary_redactions: usize,
    /// The synthetic trace's id.
    pub trace_id: String,
}

/// Which check of a self-test failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerdictError {
    /// The shield left the canary in place.
    #[error("the secret shield did not replace the canary secret")]
    CanaryNotReplaced,
    /// The collector did not accept the whole trace.
    #[error(
        "the collector at {endpoint} did not accept the synthetic trace ({exported_spans} of {SYNTHETIC_SPANS} spans exported, {dropped_items} items dropped)"
    )]
    NotAccepted {
        /// The collector endpoint.
        endpoint: String,
        /// Spans it accepted.
        exported_spans: u64,
        /// Items dropped.
        dropped_items: u64,
    },
}

impl TestExportOutcome {
    /// Whether the collector accepted the whole synthetic trace.
    pub fn accepted(&self) -> bool {
        self.exported_spans >= SYNTHETIC_SPANS && self.dropped_items == 0
    }

    /// Whether the shield replaced the canary.
    pub fn canary_replaced(&self) -> bool {
        self.canary_redactions > 0
    }

    /// `Ok` when the collector accepted the trace and the canary was
    /// replaced; otherwise which check failed.
    pub fn verdict(&self) -> Result<(), VerdictError> {
        if !self.canary_replaced() {
            return Err(VerdictError::CanaryNotReplaced);
        }
        if !self.accepted() {
            return Err(VerdictError::NotAccepted {
                endpoint: self.endpoint.clone(),
                exported_spans: self.exported_spans,
                dropped_items: self.dropped_items,
            });
        }
        Ok(())
    }
}

/// Why a self-test could not run at all (as opposed to running and failing
/// its verdict).
#[derive(Debug, thiserror::Error)]
pub enum TestExportError {
    /// The table failed validation, names an unset credential variable, or
    /// the exporter could not start.
    #[error(transparent)]
    Install(#[from] InstallError),
    /// The canary scanner could not be built.
    #[error("cannot build the canary scanner: {0}")]
    Shield(#[from] ShieldInitError),
}

/// Emit the synthetic campaign trace through `emitter`: `ah.campaign` ->
/// `ah.session` -> `gen_ai.chat`, the LLM span carrying usage, cost, a cache
/// miss with its reason and `canary` inside its prompt event, plus the token
/// and cost metrics measured inside the LLM span (their exemplar context).
/// Returns the LLM span's context and the shield's redaction count for it.
pub fn emit_synthetic_campaign_trace(
    emitter: &TelemetryEmitter,
    canary: &str,
) -> (TraceContext, usize) {
    let campaign_key = format!(
        "ah-telemetry-test-{}",
        hex::encode(rand::random::<[u8; 16]>())
    );
    let ids = SessionTraceIds::derive(&campaign_key, "ah-telemetry-test-session");
    let common = [
        ("ah.campaign_id", campaign_key.as_str()),
        ("ah.milestone_id", "M4"),
        ("ah.role", "implementer"),
        ("ah.session_id", "ah-telemetry-test-session"),
        ("ah.snapshot_provider", "none"),
    ];
    let mut campaign = SpanRecord::with_context(
        "ah.campaign",
        SpanKind::Internal,
        ids.campaign.clone(),
        None,
    );
    let mut session = SpanRecord::with_context(
        "ah.session",
        SpanKind::Internal,
        ids.session.clone(),
        Some(ids.campaign.span_id),
    );
    let mut llm = SpanRecord::child_of(
        &ids.session,
        format!("chat {SYNTHETIC_MODEL}"),
        SpanKind::Client,
    );
    for span in [&mut campaign, &mut session, &mut llm] {
        for (key, value) in common {
            span.set_attribute(key, value);
        }
    }
    llm.set_attribute("gen_ai.operation.name", "chat");
    llm.set_attribute("gen_ai.system", "anthropic");
    llm.set_attribute("gen_ai.request.model", SYNTHETIC_MODEL);
    llm.set_attribute("gen_ai.usage.input_tokens", 2168_i64);
    llm.set_attribute("gen_ai.usage.output_tokens", 40_i64);
    llm.set_attribute("ah.cost.usd", 0.00864);
    llm.set_attribute("ah.cost.microdollars", 8640_i64);
    llm.set_attribute("ah.cost.cache_outcome", "miss");
    llm.set_attribute("ah.cost.miss_reason", "cold_start");
    llm.add_event(
        EVENT_CONTENT_PROMPT,
        vec![Attribute::new(
            ATTR_PROMPT,
            format!("Deploy with GITHUB_TOKEN {canary} please"),
        )],
    );
    let context = llm.context.clone();
    let base = || {
        vec![
            Attribute::new("gen_ai.system", "anthropic"),
            Attribute::new("gen_ai.request.model", SYNTHETIC_MODEL),
            Attribute::new("ah.role", "implementer"),
            Attribute::new("ah.campaign_id", campaign_key.as_str()),
        ]
    };
    for (token_type, count) in [
        ("input", 128.0),
        ("output", 40.0),
        ("cache_write_5m", 2048.0),
    ] {
        let mut attributes = base();
        attributes.push(Attribute::new("gen_ai.token.type", token_type));
        emitter.record_metric_in(&TOKEN_USAGE, count, attributes, Some(&context));
    }
    emitter.record_metric_in(&LLM_COST_USD, 0.00864, base(), Some(&context));
    let redactions = emitter.emit(llm).redactions;
    emitter.emit(session);
    emitter.emit(campaign);
    (context, redactions)
}

/// Run the export self-test for `table`: start a dedicated exporter
/// (reporting status as `component`) for the table forced enabled, emit the
/// synthetic trace with a fresh canary through a shield that knows the canary
/// as a session secret (replacement `[REDACTED]`; the prompt is exported for
/// this trace only, so the shield's work is observable at the collector),
/// flush (bounded by `timeout`), and report what the collector accepted.
/// `env` resolves the table's credential references and the status
/// directory.
///
/// The exporter is started and the trace emitted before the returned future
/// is first polled, so `env` is not borrowed by it: the future is `Send`
/// (a REST handler awaits it) whatever `env` is.
pub fn test_export(
    table: &OtelConfig,
    component: &str,
    env: &dyn Fn(&str) -> Option<String>,
    timeout: Duration,
) -> impl std::future::Future<Output = Result<TestExportOutcome, TestExportError>> + Send + 'static
{
    let started = start_test_export(table, component, env);
    async move {
        let (pipeline, context, canary_redactions) = started?;
        pipeline.flush(timeout).await;
        let stats = pipeline.stats();
        let settings = pipeline.settings();
        Ok(TestExportOutcome {
            endpoint: settings.endpoint.clone(),
            preset: format!("{:?}", settings.vendor.preset()).to_ascii_lowercase(),
            exported_spans: stats.exported_spans,
            exported_metric_points: stats.exported_metric_points,
            dropped_items: stats.dropped.values().sum(),
            canary_redactions,
            trace_id: context.trace_id.to_string(),
        })
    }
}

/// The synchronous half of [`test_export`]: the exporter, and the emitted
/// trace's context and canary redactions.
fn start_test_export(
    table: &OtelConfig,
    component: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(Arc<crate::ExportPipeline>, TraceContext, usize), TestExportError> {
    let mut enabled = table.clone();
    enabled.enabled = true;
    let pipeline = crate::launch::start_pipeline(&enabled, component, env)?
        .expect("an enabled table starts an exporter");
    let canary = canary_secret();
    let shield = TelemetryShield::ready(vec![Arc::new(KnownValueScanner::new([(
        canary.clone(),
        REDACTED.to_string(),
    )])?)]);
    let policy = ContentPolicy {
        include_prompts: true,
        ..ContentPolicy::from_config(table)
    };
    let emitter = TelemetryEmitter::new(Arc::clone(&pipeline), shield, policy);
    let (context, canary_redactions) = emit_synthetic_campaign_trace(&emitter, &canary);
    Ok((pipeline, context, canary_redactions))
}

#[cfg(test)]
mod tests {
    //! Mocks, and why: `crate::test_support::OtlpHttpReceiver`, an
    //! in-process OTLP/HTTP collector — the assertions are about what a
    //! collector receives, and tests never contact a real vendor. The
    //! exporter, the shield and the status files are real.
    use super::*;
    use crate::test_support::OtlpHttpReceiver;

    #[test]
    fn canaries_are_fresh_and_token_shaped() {
        let (a, b) = (canary_secret(), canary_secret());
        assert_ne!(a, b);
        assert!(a.starts_with(CANARY_PREFIX));
        // `ghp_` and exactly 36 alphanumerics: a classic GitHub token.
        let body = a.strip_prefix("ghp_").unwrap();
        assert_eq!(body.len(), 36, "{a}");
        assert!(body.bytes().all(|b| b.is_ascii_alphanumeric()), "{a}");
    }

    #[tokio::test]
    async fn the_self_test_reports_acceptance_and_never_sends_the_canary() {
        let receiver = OtlpHttpReceiver::start().await;
        let status = tempfile::tempdir().unwrap();
        let status_dir = status.path().to_string_lossy().into_owned();
        let table: OtelConfig = serde_json::from_value(serde_json::json!({
            "enabled": false, "endpoint": receiver.endpoint(), "scheduled_delay_ms": 50
        }))
        .unwrap();
        let env = move |name: &str| {
            (name == crate::status::TELEMETRY_STATUS_DIR_ENV).then(|| status_dir.clone())
        };
        // A disabled table is forced enabled for the test.
        let outcome = test_export(&table, "ah-test", &env, Duration::from_secs(20)).await.unwrap();
        outcome.verdict().unwrap();
        assert_eq!(outcome.exported_spans, SYNTHETIC_SPANS);
        let bodies = receiver.raw_trace_bodies().concat();
        assert!(!bodies.windows(CANARY_PREFIX.len()).any(|w| w == CANARY_PREFIX.as_bytes()));
        assert!(bodies.windows(REDACTED.len()).any(|w| w == REDACTED.as_bytes()));
        // The dedicated exporter reported under the caller's component.
        let report =
            crate::status::read_status_dir(status.path(), crate::status::now_unix_ms()).unwrap();
        assert!(report.processes.iter().any(|p| p.status.component == "ah-test"));

        receiver.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
        let refused = test_export(&table, "ah-test", &env, Duration::from_secs(20)).await.unwrap();
        assert!(matches!(
            refused.verdict(),
            Err(VerdictError::NotAccepted { .. })
        ));
    }
}
