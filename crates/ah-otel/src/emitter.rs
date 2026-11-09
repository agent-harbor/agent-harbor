// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`TelemetryEmitter`]: the one door into the export queue.

use std::sync::Arc;

use crate::metrics::{Instrument, RecordOutcome};
use crate::pipeline::ExportPipeline;
use crate::shield::{
    ContentPolicy, ScrubReport, TelemetryShield, scrub_metric_attributes,
    scrub_telemetry_attributes,
};
use crate::span::{Attribute, AttributeValue, SpanRecord};

/// A component's (or a session's) handle on the shared [`ExportPipeline`],
/// bound to that session's [`TelemetryShield`] and [`ContentPolicy`].
///
/// [`Self::emit`] is the **only** way a span reaches the queue, and it always
/// runs [`scrub_telemetry_attributes`] first — the structural form of the
/// spec's "every exported span passes through the shield before entering the
/// OTLP batch queue".
#[derive(Clone, Debug)]
pub struct TelemetryEmitter {
    pipeline: Arc<ExportPipeline>,
    shield: TelemetryShield,
    policy: ContentPolicy,
    common: Vec<Attribute>,
}

impl TelemetryEmitter {
    /// An emitter over `pipeline` with this session's shield and policy.
    pub fn new(
        pipeline: Arc<ExportPipeline>,
        shield: TelemetryShield,
        policy: ContentPolicy,
    ) -> Self {
        Self {
            pipeline,
            shield,
            policy,
            common: Vec::new(),
        }
    }

    /// Stamp `key = value` on every span this emitter emits (unless the span
    /// sets the key itself) — e.g. `ah.session_id`.
    pub fn with_common_attribute(
        mut self,
        key: impl Into<String>,
        value: impl Into<AttributeValue>,
    ) -> Self {
        self.common.push(Attribute::new(key, value));
        self
    }

    /// The content policy.
    pub fn policy(&self) -> &ContentPolicy {
        &self.policy
    }

    /// The shield.
    pub fn shield(&self) -> &TelemetryShield {
        &self.shield
    }

    /// The pipeline.
    pub fn pipeline(&self) -> &Arc<ExportPipeline> {
        &self.pipeline
    }

    /// End (if not ended), scrub and queue `span`. Never blocks on I/O.
    pub fn emit(&self, mut span: SpanRecord) -> ScrubReport {
        span.end();
        for attr in &self.common {
            if span.attribute(&attr.key).is_none() {
                span.attributes.push(attr.clone());
            }
        }
        let report = scrub_telemetry_attributes(&mut span, &self.shield, &self.policy);
        self.pipeline.record_redactions(report.redactions);
        self.pipeline.enqueue(span);
        report
    }

    /// Scrub `attributes` and fold one measurement of `instrument` into its
    /// metric series: an increment for a counter, the new value for a gauge,
    /// an observation for a histogram. Never blocks on I/O.
    ///
    /// The emitter's common span attributes are deliberately **not** added:
    /// a per-session attribute on every metric point would multiply series
    /// cardinality, so each metric names exactly the attributes the spec's
    /// metrics table lists.
    pub fn record_metric(
        &self,
        instrument: &Instrument,
        value: f64,
        mut attributes: Vec<Attribute>,
    ) -> RecordOutcome {
        let redactions = scrub_metric_attributes(&mut attributes, &self.shield);
        self.pipeline.record_redactions(redactions);
        self.pipeline.record_metric(instrument, value, attributes)
    }
}
