// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The non-blocking OTLP export pipeline.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § Goals ("Non-blocking,
//! bounded telemetry pipeline") and the `ah.otel.exporter.dropped_items`
//! metric.
//!
//! - **Bounded queue.** [`ExportPipeline`] holds at most `max_queue_size`
//!   spans. Enqueueing takes a short mutex and never waits on I/O: when the
//!   queue is full the *oldest* span is dropped and counted as
//!   `ah.otel.reason = "queue_full"`, so a stalled collector costs the
//!   newest telemetry nothing and the caller nothing.
//! - **Own thread, own runtime.** Export runs on a dedicated OS thread with a
//!   current-thread Tokio runtime, so a caller on a PTY read loop, a daemon
//!   RPC, or an LLM stream task is never scheduled behind an export.
//! - **Batches and back-off.** The worker exports up to
//!   `max_export_batch_size` spans per request, every `scheduled_delay_ms` or
//!   sooner when a full batch is waiting. A failed batch is dropped and
//!   counted (`upstream_error`, or `timeout` past `export_timeout_ms`); the
//!   worker then backs off exponentially (capped at
//!   [`MAX_BACKOFF`]) while the queue keeps absorbing and dropping, and
//!   resumes normally once the collector accepts again.
//! - **Transports.** OTLP/HTTP with binary protobuf bodies (`POST
//!   <endpoint>/v1/traces`, `/v1/metrics`) and OTLP/gRPC
//!   (`opentelemetry.proto.collector.{trace,metrics}.v1`), per
//!   <https://opentelemetry.io/docs/specs/otlp/>.
//! - **Metrics.** Measurements recorded through
//!   [`crate::TelemetryEmitter::record_metric`] are aggregated in a bounded
//!   [`MetricStore`] (at most `max_queue_size` series; a measurement that
//!   would open another is dropped as `queue_full` on the `metrics` signal)
//!   and every changed series is exported each cycle as a cumulative point,
//!   in requests of at most `max_export_batch_size` points. A failed metrics
//!   request counts its points as dropped (`upstream_error` / `timeout`);
//!   the series stay marked changed, so the next accepted export carries
//!   their cumulative values. See [`crate::metrics`]. A producer with many
//!   series of its own records them under a named series budget
//!   ([`ExportPipeline::set_series_budget`]), apart from `max_queue_size`;
//!   a retired series ([`ExportPipeline::retire_metric`]) is removed once an
//!   export carrying its last point was accepted.
//! - **Resource.** Every request carries `service.name`,
//!   `deployment.environment.name` when configured and, for a pipeline
//!   started with one ([`ExportPipeline::start_with_instance_id`]), the
//!   stable `service.instance.id` of the process's host role (the daemon's),
//!   which a Prometheus backend receiving OTLP maps to the `instance` label
//!   (<https://prometheus.io/docs/guides/opentelemetry/>).
//! - **Drop counter.** `ah.otel.exporter.dropped_items` is kept per
//!   (`ah.otel.signal`, `ah.otel.reason`), readable through
//!   [`ExportPipeline::stats`], and exported as a cumulative monotonic OTLP
//!   `Sum` whenever it changed.
//!
//! - **Status.** A pipeline started with a [`StatusTarget`] has its worker
//!   write the process's exporter status (queue depth, export and drop
//!   counters, redactions) to a status file at least every
//!   [`crate::status::STATUS_INTERVAL`] and once more, `stopped`, at
//!   shutdown; `ah telemetry status` reads those files ([`crate::status`]).
//!
//! - **Forwarded telemetry.** Spans and metric points another process
//!   exported to this one (the session listener's ingest of a sandboxed
//!   process's telemetry, [`crate::relay`]) wait in a second bounded queue,
//!   in the OTLP form they arrived in, and are exported as they are, under the
//!   resource they arrived with, so their trace context and `service.name`
//!   reach the collector unchanged. The bound is `max_queue_size` items
//!   (spans plus points); the oldest request is dropped first and its items
//!   are counted as `queue_full` on their signal. A failed forwarded request
//!   is dropped and counted like a failed batch of this process's own.
//!
//! Nothing in this module scrubs: the only ways into the queues are
//! `pub(crate)` and are used solely by [`crate::TelemetryEmitter`] and
//! [`crate::relay`], which scrub first.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::telemetry::{OtelConfig, OtelProtocol};
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1 as metrics_proto;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans};
use prost::Message;
use tokio::sync::{Notify, oneshot};

use crate::metrics::{Instrument, MetricStore, RecordOutcome, point_count};
use crate::span::{Attribute, SpanRecord, now_unix_nanos};
use crate::status::{DroppedCount, ProcessStatus, STATUS_INTERVAL, StatusTarget};
use crate::trace_context::TraceContext;
use crate::vendor::VendorProfile;

/// Metric name of the drop counter.
pub const DROPPED_ITEMS_METRIC: &str = "ah.otel.exporter.dropped_items";
/// Upper bound of the failure back-off.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Instrumentation scope of every span this crate exports.
pub const SCOPE_NAME: &str = "agent-harbor";

/// Which signal an item belonged to (`ah.otel.signal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Signal {
    /// Spans.
    Spans,
    /// Metric export requests.
    Metrics,
}

impl Signal {
    /// The attribute value.
    pub fn as_str(self) -> &'static str {
        match self {
            Signal::Spans => "spans",
            Signal::Metrics => "metrics",
        }
    }
}

/// Why an item was dropped (`ah.otel.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DropReason {
    /// The bounded queue was full; the oldest item was evicted.
    QueueFull,
    /// The export request exceeded `export_timeout_ms`.
    Timeout,
    /// The collector refused the request or the connection failed.
    UpstreamError,
}

impl DropReason {
    /// The attribute value.
    pub fn as_str(self) -> &'static str {
        match self {
            DropReason::QueueFull => "queue_full",
            DropReason::Timeout => "timeout",
            DropReason::UpstreamError => "upstream_error",
        }
    }
}

const SIGNALS: [Signal; 2] = [Signal::Spans, Signal::Metrics];
const REASONS: [DropReason; 3] = [
    DropReason::QueueFull,
    DropReason::Timeout,
    DropReason::UpstreamError,
];

/// A resolved, ready-to-use exporter configuration.
#[derive(Clone, PartialEq, Eq)]
pub struct ExporterSettings {
    /// Wire protocol.
    pub protocol: OtelProtocol,
    /// Collector base URL (HTTP: the signal path is appended unless the URL
    /// already ends in it).
    pub endpoint: String,
    /// Request headers (credentials included — never logged).
    pub headers: Vec<(String, String)>,
    /// `service.name`.
    pub service_name: String,
    /// `deployment.environment.name`, when configured.
    pub environment: Option<String>,
    /// Queue capacity.
    pub max_queue_size: usize,
    /// Spans per request.
    pub max_export_batch_size: usize,
    /// Delay between scheduled exports.
    pub scheduled_delay: Duration,
    /// Per-request timeout.
    pub export_timeout: Duration,
    /// The preset's attribute mappings and metric decorations.
    pub vendor: VendorProfile,
    /// Where the worker reports this pipeline's status (`None`: nowhere).
    pub status: Option<StatusTarget>,
}

impl std::fmt::Debug for ExporterSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Header values are credentials: print the names only.
        f.debug_struct("ExporterSettings")
            .field("protocol", &self.protocol)
            .field("endpoint", &self.endpoint)
            .field(
                "headers",
                &self.headers.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .field("service_name", &self.service_name)
            .field("max_queue_size", &self.max_queue_size)
            .field("vendor", &self.vendor)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Why settings could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// The table failed validation.
    #[error(transparent)]
    Config(#[from] ah_config_types::telemetry::OtelConfigError),
    /// No endpoint (the `custom` preset needs one).
    #[error("[telemetry.otel] has no endpoint")]
    NoEndpoint,
    /// A referenced environment variable is unset or empty.
    #[error("[telemetry.otel] `{key}` names environment variable `{var}`, which is not set")]
    MissingEnv {
        /// The config key.
        key: String,
        /// The variable.
        var: String,
    },
    /// A referenced secret file could not be read or is empty.
    #[error("[telemetry.otel] `{key}` names secret file `{path}`, which cannot be used: {reason}")]
    SecretFile {
        /// The config key.
        key: String,
        /// The file.
        path: String,
        /// Why.
        reason: String,
    },
    /// An environment variable a preset reads has an unusable value.
    #[error("[telemetry.otel] environment variable `{var}` is invalid: {reason}")]
    InvalidEnv {
        /// The variable.
        var: String,
        /// Why.
        reason: String,
    },
}

impl ExporterSettings {
    /// Resolve a `[telemetry.otel]` table: validate it, then resolve its
    /// preset's endpoint, protocol and credential headers
    /// ([`crate::vendor::resolve_preset`]; secret files are read with
    /// `std::fs`). `env` looks up environment variables (the process
    /// environment in production). The result reports no status; see
    /// [`Self::with_status`].
    ///
    /// When `env` names a telemetry relay ([`crate::relay::TELEMETRY_RELAY_ENV`],
    /// set for a process inside a local sandbox), the table's endpoint,
    /// protocol and credentials are not used: the process exports OTLP/HTTP
    /// to the relay, authenticated as its session
    /// ([`crate::relay::relayed_settings`]).
    pub fn from_config(
        config: &OtelConfig,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, SettingsError> {
        config.validate()?;
        if let Some(relay) = crate::relay::relay_endpoint(&env) {
            return crate::relay::relayed_settings(config, &relay, &env);
        }
        let resolved =
            crate::vendor::resolve_preset(config, &env, &|path| std::fs::read_to_string(path))?;
        Ok(Self {
            protocol: resolved.protocol,
            endpoint: resolved.endpoint,
            headers: resolved.headers,
            service_name: config.effective_service_name().to_string(),
            environment: config.environment.clone(),
            max_queue_size: config.effective_max_queue_size(),
            max_export_batch_size: config.effective_max_export_batch_size(),
            scheduled_delay: Duration::from_millis(config.effective_scheduled_delay_ms()),
            export_timeout: Duration::from_millis(config.effective_export_timeout_ms()),
            vendor: VendorProfile::from_config(config),
            status: None,
        })
    }

    /// Report this pipeline's status to `status` (see [`crate::status`]).
    pub fn with_status(mut self, status: Option<StatusTarget>) -> Self {
        self.status = status;
        self
    }

    fn http_url(&self, signal_path: &str) -> String {
        let base = self.endpoint.trim_end_matches('/');
        if base.ends_with(signal_path) {
            base.to_string()
        } else {
            format!("{base}{signal_path}")
        }
    }
}

/// A point-in-time view of the pipeline's health.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PipelineStats {
    /// Spans waiting in the queue.
    pub queue_depth: usize,
    /// Spans the collector accepted.
    pub exported_spans: u64,
    /// Metric data points the collector accepted.
    pub exported_metric_points: u64,
    /// Distinct metric series held for export.
    pub metric_series: usize,
    /// Live metric series per named series budget
    /// ([`ExportPipeline::set_series_budget`]).
    pub budget_series: BTreeMap<&'static str, usize>,
    /// `ah.otel.exporter.dropped_items` per (signal, reason).
    pub dropped: BTreeMap<(Signal, DropReason), u64>,
    /// Secret occurrences the scrubber replaced before queueing.
    pub redactions_applied: u64,
}

impl PipelineStats {
    /// Total dropped items for `signal`.
    pub fn dropped_total(&self, signal: Signal) -> u64 {
        self.dropped.iter().filter(|((s, _), _)| *s == signal).map(|(_, n)| n).sum()
    }
}

struct Counters {
    dropped: [[AtomicU64; 3]; 2],
    exported_spans: AtomicU64,
    exported_metric_points: AtomicU64,
    redactions: AtomicU64,
}

impl Counters {
    fn new() -> Self {
        Self {
            dropped: Default::default(),
            exported_spans: AtomicU64::new(0),
            exported_metric_points: AtomicU64::new(0),
            redactions: AtomicU64::new(0),
        }
    }

    fn drop_items(&self, signal: Signal, reason: DropReason, n: u64) {
        if n > 0 {
            self.dropped[signal as usize][reason as usize].fetch_add(n, Ordering::Relaxed);
        }
    }

    fn snapshot(&self) -> BTreeMap<(Signal, DropReason), u64> {
        let mut map = BTreeMap::new();
        for signal in SIGNALS {
            for reason in REASONS {
                let n = self.dropped[signal as usize][reason as usize].load(Ordering::Relaxed);
                if n > 0 {
                    map.insert((signal, reason), n);
                }
            }
        }
        map
    }
}

enum Control {
    Flush(oneshot::Sender<()>),
}

/// Telemetry another process exported to this one, already scrubbed
/// ([`crate::relay`]), waiting to be exported as it arrived.
pub(crate) enum Forwarded {
    /// One resource's spans, and how many.
    Spans(ResourceSpans, u64),
    /// One resource's metrics, and how many points.
    Metrics(metrics_proto::ResourceMetrics, u64),
}

impl Forwarded {
    fn items(&self) -> u64 {
        match self {
            Forwarded::Spans(_, n) | Forwarded::Metrics(_, n) => *n,
        }
    }

    fn signal(&self) -> Signal {
        match self {
            Forwarded::Spans(..) => Signal::Spans,
            Forwarded::Metrics(..) => Signal::Metrics,
        }
    }
}

/// The bounded queue of [`Forwarded`] telemetry: at most `capacity` items.
#[derive(Default)]
struct ForwardQueue {
    entries: VecDeque<Forwarded>,
    items: u64,
}

struct Shared {
    queue: Mutex<VecDeque<SpanRecord>>,
    forwarded: Mutex<ForwardQueue>,
    metrics: Mutex<MetricStore>,
    counters: Counters,
    wake: Notify,
    control: Mutex<Vec<Control>>,
    shutdown: std::sync::atomic::AtomicBool,
    capacity: usize,
    batch: usize,
}

impl Shared {
    fn stats(&self) -> PipelineStats {
        PipelineStats {
            queue_depth: self.queue.lock().map(|q| q.len()).unwrap_or(0)
                + self.forwarded.lock().map(|q| q.items as usize).unwrap_or(0),
            exported_spans: self.counters.exported_spans.load(Ordering::Relaxed),
            exported_metric_points: self.counters.exported_metric_points.load(Ordering::Relaxed),
            metric_series: self.metrics.lock().map(|m| m.len()).unwrap_or(0),
            budget_series: self.metrics.lock().map(|m| m.budget_usage()).unwrap_or_default(),
            dropped: self.counters.snapshot(),
            redactions_applied: self.counters.redactions.load(Ordering::Relaxed),
        }
    }
}

/// Numbers the pipelines of one process in their status files.
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(0);

/// The process-wide OTLP span exporter. Cheap to share (`Arc`); dropping the
/// last handle stops the worker after one final best-effort export.
pub struct ExportPipeline {
    shared: Arc<Shared>,
    settings: ExporterSettings,
    service_instance_id: Option<String>,
}

impl std::fmt::Debug for ExportPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportPipeline").field("settings", &self.settings).finish()
    }
}

/// Why the pipeline could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The worker thread or its runtime could not be created.
    #[error("cannot start the OTLP export worker: {0}")]
    Worker(#[from] std::io::Error),
    /// The HTTP client could not be built.
    #[error("cannot build the OTLP/HTTP client: {0}")]
    Http(#[from] reqwest::Error),
    /// The gRPC endpoint is not a valid URI.
    #[error("invalid OTLP/gRPC endpoint: {0}")]
    Grpc(String),
}

impl ExportPipeline {
    /// Start the pipeline and its worker thread.
    pub fn start(settings: ExporterSettings) -> Result<Arc<Self>, StartError> {
        Self::start_with_instance_id(settings, None)
    }

    /// [`Self::start`], with `service_instance_id` on the resource of every
    /// request (`service.instance.id`,
    /// <https://opentelemetry.io/docs/specs/semconv/resource/#service>): a
    /// stable id of the exporting process's role on this host, so two
    /// machines exporting the same series stay two Prometheus `instance`s.
    pub fn start_with_instance_id(
        settings: ExporterSettings,
        service_instance_id: Option<String>,
    ) -> Result<Arc<Self>, StartError> {
        let (pipeline, mut worker) = Self::build(settings, service_instance_id)?;
        worker.write_status(false, true);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        std::thread::Builder::new()
            .name("ah-otel-export".into())
            .spawn(move || runtime.block_on(worker.run()))?;
        Ok(pipeline)
    }

    /// The pipeline and its (not yet running) worker.
    fn build(
        settings: ExporterSettings,
        service_instance_id: Option<String>,
    ) -> Result<(Arc<Self>, Worker), StartError> {
        let service_instance_id = service_instance_id.filter(|id| !id.trim().is_empty());
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::with_capacity(settings.max_queue_size.min(1024))),
            forwarded: Mutex::new(ForwardQueue::default()),
            metrics: Mutex::new(MetricStore::new(settings.max_queue_size)),
            counters: Counters::new(),
            wake: Notify::new(),
            control: Mutex::new(Vec::new()),
            shutdown: std::sync::atomic::AtomicBool::new(false),
            capacity: settings.max_queue_size.max(1),
            batch: settings.max_export_batch_size.max(1),
        });
        let worker = Worker {
            shared: Arc::clone(&shared),
            transport: Transport::new(&settings)?,
            resource: resource(&settings, service_instance_id.as_deref()),
            scheduled_delay: settings.scheduled_delay,
            export_timeout: settings.export_timeout,
            start_unix_nanos: now_unix_nanos(),
            last_metrics: BTreeMap::new(),
            status: settings.status.clone().map(|target| StatusWriter {
                template: ProcessStatus {
                    component: target.component.clone(),
                    pid: std::process::id(),
                    instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
                    preset: preset_name(&settings.vendor),
                    protocol: match settings.protocol {
                        OtelProtocol::OtlpHttp => "otlp-http".into(),
                        OtelProtocol::OtlpGrpc => "otlp-grpc".into(),
                    },
                    endpoint: settings.endpoint.clone(),
                    started_at_unix_ms: crate::status::now_unix_ms(),
                    updated_at_unix_ms: 0,
                    // Every export request is bounded by the timeout, and a
                    // cycle makes at most three before refreshing the file.
                    stale_after_ms: (STATUS_INTERVAL + settings.export_timeout * 3)
                        .as_millis()
                        .saturating_add(10_000) as u64,
                    stopped: false,
                    queue_depth: 0,
                    max_queue_size: settings.max_queue_size,
                    exported_spans: 0,
                    exported_metric_points: 0,
                    dropped_items: 0,
                    dropped: Vec::new(),
                    redactions_applied: 0,
                },
                target,
                last_write: None,
            }),
        };
        Ok((
            Arc::new(Self {
                shared,
                settings,
                service_instance_id,
            }),
            worker,
        ))
    }

    /// A pipeline whose worker never runs, so its queues are observed as
    /// they fill (tests of this crate).
    #[cfg(test)]
    pub(crate) fn build_idle(settings: ExporterSettings) -> Arc<Self> {
        Self::build(settings, None).expect("the test pipeline builds").0
    }

    /// The settings this pipeline runs with.
    pub fn settings(&self) -> &ExporterSettings {
        &self.settings
    }

    /// The `service.instance.id` on this pipeline's resource, if any.
    pub fn service_instance_id(&self) -> Option<&str> {
        self.service_instance_id.as_deref()
    }

    /// Give the producer `budget` a series limit of its own,
    /// `max_series`, apart from `max_queue_size` (see [`crate::metrics`]);
    /// setting it again replaces the limit.
    pub fn set_series_budget(&self, budget: &'static str, max_series: usize) {
        self.shared
            .metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_budget(budget, max_series);
    }

    /// Retire the (already scrubbed) series of `instrument` with
    /// `attributes`: exported once more, then removed. Returns whether the
    /// series was held.
    pub(crate) fn retire_metric(&self, instrument: &Instrument, attributes: &[Attribute]) -> bool {
        self.shared
            .metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retire(instrument, attributes)
    }

    /// Queue one (already scrubbed) span. Never blocks on I/O; evicts the
    /// oldest span when full.
    pub(crate) fn enqueue(&self, span: SpanRecord) {
        let len = {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|p| p.into_inner());
            if queue.len() >= self.shared.capacity {
                queue.pop_front();
                self.shared.counters.drop_items(Signal::Spans, DropReason::QueueFull, 1);
            }
            queue.push_back(span);
            queue.len()
        };
        if len >= self.shared.batch {
            self.shared.wake.notify_one();
        }
    }

    /// Queue telemetry another process exported (already scrubbed by
    /// [`crate::relay`]). Never blocks on I/O. When the forwarded items would
    /// exceed `max_queue_size`, the oldest forwarded requests are dropped and
    /// counted (`queue_full`); a single request larger than the whole bound
    /// is dropped itself.
    pub(crate) fn enqueue_forwarded(&self, entry: Forwarded) {
        let capacity = self.shared.capacity as u64;
        let items = entry.items();
        if items == 0 {
            return;
        }
        if items > capacity {
            self.shared.counters.drop_items(entry.signal(), DropReason::QueueFull, items);
            return;
        }
        let mut queue = self.shared.forwarded.lock().unwrap_or_else(|p| p.into_inner());
        while queue.items + items > capacity {
            let Some(oldest) = queue.entries.pop_front() else {
                break;
            };
            queue.items -= oldest.items();
            self.shared
                .counters
                .drop_items(oldest.signal(), DropReason::QueueFull, oldest.items());
        }
        queue.items += items;
        queue.entries.push_back(entry);
    }

    /// Fold one (already scrubbed) measurement into its metric series.
    /// Never blocks on I/O; a measurement past the series bound is dropped
    /// and counted (`metrics` / `queue_full`). `exemplar` is the trace the
    /// measurement was taken in; it is attached to the series' point only
    /// when the preset asks for exemplars ([`VendorProfile::exemplars`]).
    pub(crate) fn record_metric(
        &self,
        budget: Option<&'static str>,
        instrument: &Instrument,
        value: f64,
        attributes: Vec<Attribute>,
        exemplar: Option<&TraceContext>,
    ) -> RecordOutcome {
        let exemplar = exemplar.filter(|_| self.settings.vendor.exemplars());
        let outcome = self.shared.metrics.lock().unwrap_or_else(|p| p.into_inner()).record_in(
            budget,
            instrument,
            value,
            attributes,
            now_unix_nanos(),
            exemplar,
        );
        match outcome {
            RecordOutcome::DroppedSeriesLimit => {
                self.shared.counters.drop_items(Signal::Metrics, DropReason::QueueFull, 1)
            }
            RecordOutcome::Rejected => {
                tracing::debug!(
                    metric = instrument.name,
                    value,
                    "rejected metric measurement"
                )
            }
            RecordOutcome::Recorded => {}
        }
        outcome
    }

    /// Current queue depth, export and drop counters.
    pub fn stats(&self) -> PipelineStats {
        self.shared.stats()
    }

    /// Account scrubber redactions for [`Self::stats`].
    pub(crate) fn record_redactions(&self, n: usize) {
        if n > 0 {
            self.shared.counters.redactions.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    /// Export everything queued now (and the drop counter, if changed) and
    /// wait up to `timeout` for the worker to finish. Returns `false` on
    /// timeout. Intended for shutdown paths and tests; the hot path never
    /// calls it.
    pub async fn flush(&self, timeout: Duration) -> bool {
        let (tx, rx) = oneshot::channel();
        self.shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Control::Flush(tx));
        self.shared.wake.notify_one();
        matches!(tokio::time::timeout(timeout, rx).await, Ok(Ok(())))
    }
}

impl Drop for ExportPipeline {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        self.shared.wake.notify_one();
    }
}

fn preset_name(vendor: &VendorProfile) -> String {
    use ah_config_types::telemetry::OtelPreset;
    match vendor.preset() {
        OtelPreset::Langfuse => "langfuse",
        OtelPreset::Datadog => "datadog",
        OtelPreset::Grafana => "grafana",
        OtelPreset::Honeycomb => "honeycomb",
        OtelPreset::Custom => "custom",
    }
    .to_string()
}

/// Writes one pipeline's status file (worker thread only).
struct StatusWriter {
    target: StatusTarget,
    template: ProcessStatus,
    last_write: Option<std::time::Instant>,
}

fn string_kv(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_string())),
        }),
        ..Default::default()
    }
}

fn resource(settings: &ExporterSettings, service_instance_id: Option<&str>) -> Resource {
    let mut attributes = vec![string_kv("service.name", &settings.service_name)];
    if let Some(environment) = &settings.environment {
        attributes.push(string_kv("deployment.environment.name", environment));
    }
    if let Some(instance) = service_instance_id {
        attributes.push(string_kv("service.instance.id", instance));
    }
    Resource {
        attributes,
        ..Default::default()
    }
}

fn scope() -> InstrumentationScope {
    InstrumentationScope {
        name: SCOPE_NAME.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        ..Default::default()
    }
}

enum Transport {
    Http {
        client: reqwest::Client,
        traces_url: String,
        metrics_url: String,
        headers: reqwest::header::HeaderMap,
    },
    Grpc {
        channel: tonic::transport::Channel,
        headers: Vec<(
            tonic::metadata::AsciiMetadataKey,
            tonic::metadata::AsciiMetadataValue,
        )>,
    },
}

#[derive(Debug)]
enum ExportFailure {
    Timeout,
    Upstream(String),
}

impl Transport {
    fn new(settings: &ExporterSettings) -> Result<Self, StartError> {
        match settings.protocol {
            OtelProtocol::OtlpHttp => {
                let mut headers = reqwest::header::HeaderMap::new();
                for (name, value) in &settings.headers {
                    if let (Ok(name), Ok(mut value)) = (
                        reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                        reqwest::header::HeaderValue::from_str(value),
                    ) {
                        value.set_sensitive(true);
                        headers.insert(name, value);
                    }
                }
                headers.insert(
                    reqwest::header::CONTENT_TYPE,
                    reqwest::header::HeaderValue::from_static("application/x-protobuf"),
                );
                Ok(Transport::Http {
                    client: reqwest::Client::builder().timeout(settings.export_timeout).build()?,
                    traces_url: settings.http_url("/v1/traces"),
                    metrics_url: settings.http_url("/v1/metrics"),
                    headers,
                })
            }
            OtelProtocol::OtlpGrpc => {
                let mut endpoint =
                    tonic::transport::Endpoint::from_shared(settings.endpoint.clone())
                        .map_err(|e| StartError::Grpc(e.to_string()))?
                        .timeout(settings.export_timeout)
                        .connect_timeout(settings.export_timeout);
                if settings.endpoint.starts_with("https://") {
                    endpoint = endpoint
                        .tls_config(tonic::transport::ClientTlsConfig::new().with_native_roots())
                        .map_err(|e| StartError::Grpc(e.to_string()))?;
                }
                let headers = settings
                    .headers
                    .iter()
                    .filter_map(|(name, value)| Some((name.parse().ok()?, value.parse().ok()?)))
                    .collect();
                Ok(Transport::Grpc {
                    // Lazy: the first export connects, so start never blocks
                    // on (or fails because of) an unreachable collector.
                    channel: endpoint.connect_lazy(),
                    headers,
                })
            }
        }
    }

    async fn post(
        client: &reqwest::Client,
        url: &str,
        headers: &reqwest::header::HeaderMap,
        body: Vec<u8>,
    ) -> Result<(), ExportFailure> {
        let response =
            client.post(url).headers(headers.clone()).body(body).send().await.map_err(|e| {
                if e.is_timeout() {
                    ExportFailure::Timeout
                } else {
                    ExportFailure::Upstream(e.without_url().to_string())
                }
            })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(ExportFailure::Upstream(format!(
                "HTTP {}",
                response.status()
            )))
        }
    }

    fn grpc_request<T>(
        message: T,
        headers: &[(
            tonic::metadata::AsciiMetadataKey,
            tonic::metadata::AsciiMetadataValue,
        )],
    ) -> tonic::Request<T> {
        let mut request = tonic::Request::new(message);
        for (name, value) in headers {
            request.metadata_mut().insert(name.clone(), value.clone());
        }
        request
    }

    fn grpc_failure(status: tonic::Status) -> ExportFailure {
        if status.code() == tonic::Code::DeadlineExceeded {
            ExportFailure::Timeout
        } else {
            ExportFailure::Upstream(format!("gRPC {:?}: {}", status.code(), status.message()))
        }
    }

    async fn export_traces(&self, request: ExportTraceServiceRequest) -> Result<(), ExportFailure> {
        match self {
            Transport::Http {
                client,
                traces_url,
                headers,
                ..
            } => Self::post(client, traces_url, headers, request.encode_to_vec()).await,
            Transport::Grpc { channel, headers } => TraceServiceClient::new(channel.clone())
                .export(Self::grpc_request(request, headers))
                .await
                .map(|_| ())
                .map_err(Self::grpc_failure),
        }
    }

    async fn export_metrics(
        &self,
        request: ExportMetricsServiceRequest,
    ) -> Result<(), ExportFailure> {
        match self {
            Transport::Http {
                client,
                metrics_url,
                headers,
                ..
            } => Self::post(client, metrics_url, headers, request.encode_to_vec()).await,
            Transport::Grpc { channel, headers } => MetricsServiceClient::new(channel.clone())
                .export(Self::grpc_request(request, headers))
                .await
                .map(|_| ())
                .map_err(Self::grpc_failure),
        }
    }
}

struct Worker {
    shared: Arc<Shared>,
    transport: Transport,
    resource: Resource,
    scheduled_delay: Duration,
    export_timeout: Duration,
    start_unix_nanos: u64,
    last_metrics: BTreeMap<(Signal, DropReason), u64>,
    status: Option<StatusWriter>,
}

impl Worker {
    /// Write the status file. After an export cycle (`after_cycle`) or at
    /// shutdown (`stopped`) it is always written, so a flush returns only
    /// once the file shows that cycle's counters; an idle wake-up writes at
    /// most every quarter [`STATUS_INTERVAL`] (a flood of wake-ups while
    /// backing off must not turn into a flood of writes). A write error is
    /// logged and never stops the worker.
    fn write_status(&mut self, stopped: bool, after_cycle: bool) {
        let stats = self.shared.stats();
        let Some(writer) = self.status.as_mut() else {
            return;
        };
        let now = std::time::Instant::now();
        if !stopped
            && !after_cycle
            && writer
                .last_write
                .is_some_and(|last| now.duration_since(last) < STATUS_INTERVAL / 4)
        {
            return;
        }
        writer.last_write = Some(now);
        let mut status = writer.template.clone();
        status.updated_at_unix_ms = crate::status::now_unix_ms();
        status.stopped = stopped;
        status.queue_depth = stats.queue_depth;
        status.exported_spans = stats.exported_spans;
        status.exported_metric_points = stats.exported_metric_points;
        status.redactions_applied = stats.redactions_applied;
        status.dropped_items = stats.dropped.values().sum();
        status.dropped = stats
            .dropped
            .iter()
            .map(|((signal, reason), count)| DroppedCount {
                signal: signal.as_str().into(),
                reason: reason.as_str().into(),
                count: *count,
            })
            .collect();
        if let Err(error) = crate::status::write_status(&writer.target.dir, &status) {
            tracing::debug!(%error, dir = %writer.target.dir.display(), "cannot write the OTLP exporter status file");
        }
    }

    async fn run(mut self) {
        // While backing off after a failure, no export is attempted before
        // `retry_at` unless a flush or shutdown forces one; the queue keeps
        // absorbing (and dropping oldest) in the meantime. The worker wakes
        // at least every `STATUS_INTERVAL` to refresh its status file.
        let mut backoff: Option<Duration> = None;
        let mut retry_at = tokio::time::Instant::now();
        let mut next_export = tokio::time::Instant::now() + self.scheduled_delay;
        loop {
            let now = tokio::time::Instant::now();
            let due = next_export.max(retry_at);
            let wait = due.saturating_duration_since(now).min(STATUS_INTERVAL);
            let notified = tokio::time::timeout(wait, self.shared.wake.notified()).await.is_ok();
            let shutdown = self.shared.shutdown.load(Ordering::Acquire);
            let flushes: Vec<Control> =
                std::mem::take(&mut *self.shared.control.lock().unwrap_or_else(|p| p.into_inner()));
            let forced = shutdown || !flushes.is_empty();
            let now = tokio::time::Instant::now();
            // A wake-up without a flush or shutdown means a full batch is
            // waiting: export it now rather than at the scheduled time.
            let due = now >= next_export || notified;
            if !forced && (now < retry_at || !due) {
                self.write_status(false, false);
                continue;
            }
            let spans_ok = self.export_queued().await;
            let metrics_ok = self.export_instruments().await;
            let forwarded_ok = self.export_forwarded().await;
            self.export_drop_metric().await;
            let ok = spans_ok && metrics_ok && forwarded_ok;
            next_export = tokio::time::Instant::now() + self.scheduled_delay;
            if ok {
                backoff = None;
            } else {
                let next = backoff
                    .map(|b| (b * 2).min(MAX_BACKOFF))
                    .unwrap_or(self.scheduled_delay.min(MAX_BACKOFF));
                backoff = Some(next);
                retry_at = tokio::time::Instant::now() + next;
            }
            self.write_status(shutdown, true);
            for Control::Flush(ack) in flushes {
                let _ = ack.send(());
            }
            if shutdown {
                return;
            }
        }
    }

    /// Export the queue in batches of at most `max_export_batch_size` until
    /// it is empty. The first failed batch is dropped and counted, and the
    /// rest stays queued for the next attempt. Returns `false` on failure.
    async fn export_queued(&mut self) -> bool {
        loop {
            let batch: Vec<SpanRecord> = {
                let mut queue = self.shared.queue.lock().unwrap_or_else(|p| p.into_inner());
                let n = queue.len().min(self.shared.batch);
                queue.drain(..n).collect()
            };
            if batch.is_empty() {
                return true;
            }
            let count = batch.len() as u64;
            let request = ExportTraceServiceRequest {
                resource_spans: vec![ResourceSpans {
                    resource: Some(self.resource.clone()),
                    scope_spans: vec![ScopeSpans {
                        scope: Some(scope()),
                        spans: batch.iter().map(SpanRecord::to_proto).collect(),
                        schema_url: String::new(),
                    }],
                    schema_url: String::new(),
                }],
            };
            let result = match tokio::time::timeout(
                self.export_timeout,
                self.transport.export_traces(request),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(ExportFailure::Timeout),
            };
            match result {
                Ok(()) => {
                    self.shared.counters.exported_spans.fetch_add(count, Ordering::Relaxed);
                }
                Err(failure) => {
                    let reason = match failure {
                        ExportFailure::Timeout => DropReason::Timeout,
                        ExportFailure::Upstream(detail) => {
                            tracing::debug!(%detail, "OTLP span export failed");
                            DropReason::UpstreamError
                        }
                    };
                    self.shared.counters.drop_items(Signal::Spans, reason, count);
                    return false;
                }
            }
        }
    }

    /// Export the forwarded telemetry ([`ExportPipeline::enqueue_forwarded`])
    /// one request per entry, each under the resource it arrived with, until
    /// the queue is empty. The first failed request is dropped and counted,
    /// and the rest stays queued for the next attempt. Returns `false` on
    /// failure.
    async fn export_forwarded(&mut self) -> bool {
        loop {
            let entry = {
                let mut queue = self.shared.forwarded.lock().unwrap_or_else(|p| p.into_inner());
                let entry = queue.entries.pop_front();
                if let Some(entry) = &entry {
                    queue.items -= entry.items();
                }
                entry
            };
            let Some(entry) = entry else {
                return true;
            };
            let (signal, items) = (entry.signal(), entry.items());
            let export = async {
                match entry {
                    Forwarded::Spans(resource_spans, _) => {
                        self.transport
                            .export_traces(ExportTraceServiceRequest {
                                resource_spans: vec![resource_spans],
                            })
                            .await
                    }
                    Forwarded::Metrics(resource_metrics, _) => {
                        self.transport
                            .export_metrics(ExportMetricsServiceRequest {
                                resource_metrics: vec![resource_metrics],
                            })
                            .await
                    }
                }
            };
            let result = match tokio::time::timeout(self.export_timeout, export).await {
                Ok(result) => result,
                Err(_) => Err(ExportFailure::Timeout),
            };
            match result {
                Ok(()) => {
                    let counter = match signal {
                        Signal::Spans => &self.shared.counters.exported_spans,
                        Signal::Metrics => &self.shared.counters.exported_metric_points,
                    };
                    counter.fetch_add(items, Ordering::Relaxed);
                }
                Err(failure) => {
                    let reason = match failure {
                        ExportFailure::Timeout => DropReason::Timeout,
                        ExportFailure::Upstream(detail) => {
                            tracing::debug!(%detail, "OTLP export of forwarded telemetry failed");
                            DropReason::UpstreamError
                        }
                    };
                    self.shared.counters.drop_items(signal, reason, items);
                    return false;
                }
            }
        }
    }

    /// Export every metric series that changed since its last accepted
    /// export, in requests of at most `max_export_batch_size` points.
    /// Returns `false` when a request failed: its points are counted as
    /// dropped and its series are marked changed again, so the next accepted
    /// export carries their cumulative values.
    async fn export_instruments(&mut self) -> bool {
        loop {
            let (metrics, keys) = self
                .shared
                .metrics
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take_changed(self.start_unix_nanos, self.shared.batch);
            if keys.is_empty() {
                return true;
            }
            let points = point_count(&metrics);
            let request = self.metrics_request(metrics);
            let result =
                tokio::time::timeout(self.export_timeout, self.transport.export_metrics(request))
                    .await;
            let reason = match result {
                Ok(Ok(())) => {
                    self.shared
                        .counters
                        .exported_metric_points
                        .fetch_add(points, Ordering::Relaxed);
                    // A retired series' last point was accepted: drop it.
                    self.shared
                        .metrics
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .forget_retired(&keys);
                    continue;
                }
                Ok(Err(ExportFailure::Upstream(detail))) => {
                    tracing::debug!(%detail, "OTLP metrics export failed");
                    DropReason::UpstreamError
                }
                Ok(Err(ExportFailure::Timeout)) | Err(_) => DropReason::Timeout,
            };
            self.shared.counters.drop_items(Signal::Metrics, reason, points);
            self.shared
                .metrics
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .mark_changed(&keys);
            return false;
        }
    }

    /// One OTLP metrics export request carrying `metrics` under this
    /// pipeline's resource and scope.
    fn metrics_request(&self, metrics: Vec<metrics_proto::Metric>) -> ExportMetricsServiceRequest {
        ExportMetricsServiceRequest {
            resource_metrics: vec![metrics_proto::ResourceMetrics {
                resource: Some(self.resource.clone()),
                scope_metrics: vec![metrics_proto::ScopeMetrics {
                    scope: Some(scope()),
                    metrics,
                    schema_url: String::new(),
                }],
                schema_url: String::new(),
            }],
        }
    }

    /// Export `ah.otel.exporter.dropped_items` when it changed since the last
    /// successful metric export.
    async fn export_drop_metric(&mut self) {
        let snapshot = self.shared.counters.snapshot();
        if snapshot.is_empty() || snapshot == self.last_metrics {
            return;
        }
        let now = now_unix_nanos();
        let data_points = snapshot
            .iter()
            .map(|((signal, reason), n)| metrics_proto::NumberDataPoint {
                attributes: vec![
                    string_kv("ah.otel.signal", signal.as_str()),
                    string_kv("ah.otel.reason", reason.as_str()),
                ],
                start_time_unix_nano: self.start_unix_nanos,
                time_unix_nano: now,
                value: Some(metrics_proto::number_data_point::Value::AsInt(
                    i64::try_from(*n).unwrap_or(i64::MAX),
                )),
                ..Default::default()
            })
            .collect();
        let request = self.metrics_request(vec![metrics_proto::Metric {
            name: DROPPED_ITEMS_METRIC.to_string(),
            description: "Telemetry items the OTLP exporter dropped".to_string(),
            unit: "{item}".to_string(),
            data: Some(metrics_proto::metric::Data::Sum(metrics_proto::Sum {
                data_points,
                aggregation_temporality: metrics_proto::AggregationTemporality::Cumulative as i32,
                is_monotonic: true,
            })),
            ..Default::default()
        }]);
        let result =
            tokio::time::timeout(self.export_timeout, self.transport.export_metrics(request)).await;
        match result {
            Ok(Ok(())) => self.last_metrics = snapshot,
            Ok(Err(ExportFailure::Upstream(_))) => {
                self.shared.counters.drop_items(Signal::Metrics, DropReason::UpstreamError, 1)
            }
            Ok(Err(ExportFailure::Timeout)) | Err(_) => {
                self.shared.counters.drop_items(Signal::Metrics, DropReason::Timeout, 1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The queue is exercised with the worker held back, so eviction is
    //! observed deterministically. The one network peer is a local
    //! listener standing in for an unreachable collector (no mock of the
    //! exporter itself).
    use super::*;
    use crate::span::{SpanKind, SpanRecord};

    fn settings(endpoint: String, capacity: usize) -> ExporterSettings {
        ExporterSettings {
            protocol: OtelProtocol::OtlpHttp,
            endpoint,
            headers: Vec::new(),
            service_name: "test".into(),
            environment: None,
            max_queue_size: capacity,
            max_export_batch_size: capacity,
            scheduled_delay: Duration::from_millis(50),
            export_timeout: Duration::from_millis(300),
            vendor: VendorProfile::Generic,
            status: None,
        }
    }

    /// The test receiver (`test_support::OtlpHttpReceiver`) accepts any
    /// path ending in the signal path (Langfuse's base path), so the exact
    /// URL the exporter posts to is pinned here.
    #[test]
    fn http_url_appends_the_signal_path_once() {
        let url = |endpoint: &str| settings(endpoint.into(), 1).http_url("/v1/traces");
        assert_eq!(
            url("http://127.0.0.1:4318"),
            "http://127.0.0.1:4318/v1/traces"
        );
        assert_eq!(
            url("http://127.0.0.1:4318/"),
            "http://127.0.0.1:4318/v1/traces"
        );
        assert_eq!(
            url("https://cloud.langfuse.com/api/public/otel"),
            "https://cloud.langfuse.com/api/public/otel/v1/traces"
        );
        assert_eq!(
            url("http://collector:4318/v1/traces"),
            "http://collector:4318/v1/traces"
        );
    }

    #[tokio::test]
    async fn full_queue_drops_oldest_and_failed_exports_are_counted_by_reason() {
        // Accepts TCP connections and never answers: a hanging collector.
        let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = blackhole.local_addr().unwrap();
        let _hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = blackhole.accept().await {
                held.push(stream);
            }
        });
        let (pipeline, worker) =
            ExportPipeline::build(settings(format!("http://{address}"), 4), None).unwrap();
        let start = std::time::Instant::now();
        for i in 0..10 {
            pipeline.enqueue(SpanRecord::root(format!("span-{i}"), SpanKind::Internal));
        }
        // Enqueueing never waited on the (hanging) collector.
        assert!(start.elapsed() < Duration::from_millis(100));
        let stats = pipeline.stats();
        assert_eq!(stats.queue_depth, 4);
        assert_eq!(
            stats.dropped.get(&(Signal::Spans, DropReason::QueueFull)),
            Some(&6)
        );
        let names: Vec<String> = pipeline
            .shared
            .queue
            .lock()
            .unwrap()
            .iter()
            .map(|span| span.name.clone())
            .collect();
        assert_eq!(names, ["span-6", "span-7", "span-8", "span-9"]);

        let mut worker = worker;
        assert!(!worker.export_queued().await);
        let stats = pipeline.stats();
        assert_eq!(
            stats.dropped.get(&(Signal::Spans, DropReason::Timeout)),
            Some(&4)
        );
        assert_eq!(stats.dropped_total(Signal::Spans), 10);
        assert_eq!(stats.queue_depth, 0);
    }
}
