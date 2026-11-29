// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OTLP metrics: instruments, in-process aggregation and their encoding
//! (OpenTelemetry export, milestone M3).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "OpenTelemetry
//! Metrics" and § "Exporter Pipeline". Like spans, metrics carry no
//! OpenTelemetry SDK: a component records a measurement against a static
//! [`Instrument`] through [`crate::TelemetryEmitter::record_metric`] (which
//! scrubs the attributes first), the measurement is folded into a
//! [`MetricStore`] series under a short mutex — never I/O — and the export
//! worker sends every series that changed since the last accepted export as
//! one cumulative data point.
//!
//! - **Temporality.** Every point is cumulative from the pipeline's start
//!   (`start_time_unix_nano`), the temporality Prometheus-compatible backends
//!   expect. A failed export loses that export only: its series stay marked
//!   changed and the next export carries their (still cumulative) values.
//! - **Instruments.** [`InstrumentKind::Counter`] is a monotonic OTLP `Sum`,
//!   [`InstrumentKind::Gauge`] an OTLP `Gauge` holding the last value, and
//!   [`InstrumentKind::Histogram`] an explicit-bucket OTLP `Histogram`.
//! - **Bounded.** At most `max_series` distinct (instrument, attributes)
//!   series are kept; a measurement that would open one more is dropped and
//!   counted as `ah.otel.exporter.dropped_items{ah.otel.signal="metrics",
//!   ah.otel.reason="queue_full"}`, so attribute cardinality cannot grow the
//!   recorder's or the proxy's memory without bound.
//! - **Series budgets.** A producer that records many series of its own
//!   (the daemon's VCS activity metrics, `specs/VCS-Activity-Metrics.md`
//!   § "Cardinality") records them under a named budget
//!   ([`MetricStore::set_budget`], [`crate::TelemetryEmitter::with_series_budget`]):
//!   its series count against that budget's limit only, never against
//!   `max_series`, so neither can crowd out the other.
//! - **Retirement.** A gauge series its producer no longer reports is
//!   retired ([`MetricStore::retire`]): exported once more with its last
//!   value, then removed, so it neither stays in the store nor holds a
//!   place in its limit.
//!
//! - **Exemplars.** A measurement recorded with the trace it was taken in
//!   ([`MetricStore::record_with_exemplar`]) leaves that trace's `trace_id`
//!   and `span_id` on its series as the point's OTLP `Exemplar` (the latest
//!   one per series), which Grafana uses to jump from a Prometheus panel to
//!   the Tempo trace. The pipeline passes exemplars only for presets that
//!   ask for them (`grafana`).
//!
//! The data model is the OTLP metrics protocol:
//! <https://opentelemetry.io/docs/specs/otlp/> and
//! <https://opentelemetry.io/docs/specs/otel/metrics/data-model/>.

use std::collections::BTreeMap;

use opentelemetry_proto::tonic::metrics::v1 as proto;

use crate::span::Attribute;
use crate::trace_context::TraceContext;

/// What an [`Instrument`] aggregates into.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InstrumentKind {
    /// A monotonic counter: measurements are non-negative increments, summed
    /// into a cumulative OTLP `Sum` with `is_monotonic = true`.
    Counter,
    /// A gauge: the last measurement wins (OTLP `Gauge`).
    Gauge,
    /// An explicit-bucket histogram (OTLP `Histogram`). `bounds` are the
    /// ascending upper bucket boundaries; there is one more bucket than
    /// bounds (the overflow bucket).
    Histogram {
        /// Ascending bucket boundaries.
        bounds: &'static [f64],
    },
}

/// Whether a counter's or gauge's points carry integers or doubles
/// (OTLP `NumberDataPoint.as_int` / `as_double`). Histograms are always
/// double-valued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    /// `as_int`.
    Int,
    /// `as_double`.
    Double,
}

/// A static instrument description: name, unit and aggregation. Declared as
/// a `const` by the component that owns the metric, so its identity cannot
/// drift between call sites.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Instrument {
    /// Metric name (`ah.prevented_halts.count`, …).
    pub name: &'static str,
    /// Human-readable description.
    pub description: &'static str,
    /// UCUM unit (`{recovery}`, `By`, `1`, `USD`, …).
    pub unit: &'static str,
    /// Aggregation.
    pub kind: InstrumentKind,
    /// Point value type (counters and gauges).
    pub value_type: ValueType,
}

/// Why a measurement was not recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOutcome {
    /// Folded into its series.
    Recorded,
    /// It would have opened a series past the cardinality bound.
    DroppedSeriesLimit,
    /// Not a valid measurement for the instrument (a negative or non-finite
    /// counter increment, a non-finite gauge or histogram value), or the
    /// name is already registered with a different instrument.
    Rejected,
}

#[derive(Debug, Clone)]
enum Aggregation {
    Sum(f64),
    Gauge(f64),
    Histogram {
        count: u64,
        sum: f64,
        min: f64,
        max: f64,
        buckets: Vec<u64>,
    },
}

#[derive(Debug, Clone)]
struct Series {
    instrument: Instrument,
    attributes: Vec<Attribute>,
    aggregation: Aggregation,
    last_unix_nanos: u64,
    changed: bool,
    /// The latest measurement's trace, when one was given.
    exemplar: Option<proto::Exemplar>,
    /// The budget the series counts against (`None`: the shared
    /// `max_series`).
    budget: Option<&'static str>,
    /// Retired: exported once more, then removed
    /// ([`MetricStore::forget_retired`]). A retiring series counts against no
    /// limit.
    retiring: bool,
}

/// One series' identity: the instrument name and its attributes rendered in
/// key order (attribute order never splits a series).
pub type SeriesKey = (String, String);

fn series_key(name: &str, attributes: &[Attribute]) -> SeriesKey {
    let mut sorted: Vec<&Attribute> = attributes.iter().collect();
    sorted.sort_by(|a, b| a.key.cmp(&b.key));
    let mut rendered = String::new();
    for attr in sorted {
        rendered.push_str(&attr.key);
        rendered.push('\u{1f}');
        rendered.push_str(&format!("{:?}", attr.value));
        rendered.push('\u{1e}');
    }
    (name.to_string(), rendered)
}

/// The cumulative state of every metric series a pipeline exports.
#[derive(Debug)]
pub struct MetricStore {
    series: BTreeMap<SeriesKey, Series>,
    instruments: BTreeMap<&'static str, Instrument>,
    max_series: usize,
    /// The named budgets' limits.
    budgets: BTreeMap<&'static str, usize>,
}

impl MetricStore {
    /// An empty store keeping at most `max_series` series.
    pub fn new(max_series: usize) -> Self {
        Self {
            series: BTreeMap::new(),
            instruments: BTreeMap::new(),
            max_series: max_series.max(1),
            budgets: BTreeMap::new(),
        }
    }

    /// Give the producer `budget` a limit of its own: at most `max_series`
    /// live (not retiring) series recorded under it, apart from the shared
    /// `max_series`. Setting it again replaces the limit; series already held
    /// stay.
    pub fn set_budget(&mut self, budget: &'static str, max_series: usize) {
        self.budgets.insert(budget, max_series.max(1));
    }

    /// The live (not retiring) series counting against `budget` (`None`:
    /// the shared limit).
    pub fn live_series(&self, budget: Option<&str>) -> usize {
        self.series
            .values()
            .filter(|series| !series.retiring && series.budget == budget)
            .count()
    }

    /// The live series of every named budget.
    pub fn budget_usage(&self) -> BTreeMap<&'static str, usize> {
        let mut usage: BTreeMap<&'static str, usize> =
            self.budgets.keys().map(|name| (*name, 0)).collect();
        for series in self.series.values() {
            if let (Some(name), false) = (series.budget, series.retiring) {
                *usage.entry(name).or_default() += 1;
            }
        }
        usage
    }

    /// The limit of `budget` (`None`: the shared one). A budget never set
    /// has no room.
    fn limit_of(&self, budget: Option<&str>) -> usize {
        match budget {
            None => self.max_series,
            Some(name) => self.budgets.get(name).copied().unwrap_or(0),
        }
    }

    /// Number of series held.
    pub fn len(&self) -> usize {
        self.series.len()
    }

    /// Whether no series is held.
    pub fn is_empty(&self) -> bool {
        self.series.is_empty()
    }

    /// Fold one measurement of `instrument` into the series `attributes`
    /// name, stamped `now_unix_nanos`.
    pub fn record(
        &mut self,
        instrument: &Instrument,
        value: f64,
        attributes: Vec<Attribute>,
        now_unix_nanos: u64,
    ) -> RecordOutcome {
        self.record_with_exemplar(instrument, value, attributes, now_unix_nanos, None)
    }

    /// [`Self::record`], leaving `exemplar` — the trace the measurement was
    /// taken in — on the series as its point's exemplar.
    pub fn record_with_exemplar(
        &mut self,
        instrument: &Instrument,
        value: f64,
        attributes: Vec<Attribute>,
        now_unix_nanos: u64,
        exemplar: Option<&TraceContext>,
    ) -> RecordOutcome {
        self.record_in(
            None,
            instrument,
            value,
            attributes,
            now_unix_nanos,
            exemplar,
        )
    }

    /// [`Self::record_with_exemplar`] under `budget` ([`Self::set_budget`];
    /// `None`: the shared limit). A series opened under one budget stays in
    /// it; a measurement naming a budget never set is dropped
    /// ([`RecordOutcome::DroppedSeriesLimit`]) rather than taken from the
    /// shared limit. Recording a retiring series revives it, if its budget
    /// has room.
    pub fn record_in(
        &mut self,
        budget: Option<&'static str>,
        instrument: &Instrument,
        value: f64,
        attributes: Vec<Attribute>,
        now_unix_nanos: u64,
        exemplar: Option<&TraceContext>,
    ) -> RecordOutcome {
        if !value.is_finite() || (instrument.kind == InstrumentKind::Counter && value < 0.0) {
            return RecordOutcome::Rejected;
        }
        // One name is one instrument: a second declaration with another
        // kind or unit would make the exported metric ambiguous.
        match self.instruments.get(instrument.name) {
            Some(existing) if existing != instrument => return RecordOutcome::Rejected,
            Some(_) => {}
            None => {
                self.instruments.insert(instrument.name, *instrument);
            }
        }
        let key = series_key(instrument.name, &attributes);
        let (owner, live) = match self.series.get(&key) {
            Some(existing) => (existing.budget, !existing.retiring),
            None => (budget, false),
        };
        if !live && self.live_series(owner) >= self.limit_of(owner) {
            return RecordOutcome::DroppedSeriesLimit;
        }
        let series = self.series.entry(key).or_insert_with(|| Series {
            instrument: *instrument,
            attributes,
            aggregation: match instrument.kind {
                InstrumentKind::Counter => Aggregation::Sum(0.0),
                InstrumentKind::Gauge => Aggregation::Gauge(0.0),
                InstrumentKind::Histogram { bounds } => Aggregation::Histogram {
                    count: 0,
                    sum: 0.0,
                    min: f64::INFINITY,
                    max: f64::NEG_INFINITY,
                    buckets: vec![0; bounds.len() + 1],
                },
            },
            last_unix_nanos: now_unix_nanos,
            changed: false,
            exemplar: None,
            budget: owner,
            retiring: false,
        });
        series.retiring = false;
        match &mut series.aggregation {
            Aggregation::Sum(total) => *total += value,
            Aggregation::Gauge(last) => *last = value,
            Aggregation::Histogram {
                count,
                sum,
                min,
                max,
                buckets,
            } => {
                let bounds = match instrument.kind {
                    InstrumentKind::Histogram { bounds } => bounds,
                    _ => &[],
                };
                // OTLP explicit buckets: bucket i holds values in
                // (bounds[i-1], bounds[i]]; the last one holds the rest.
                let index = bounds.iter().position(|bound| value <= *bound).unwrap_or(bounds.len());
                if let Some(bucket) = buckets.get_mut(index) {
                    *bucket += 1;
                }
                *count += 1;
                *sum += value;
                *min = min.min(value);
                *max = max.max(value);
            }
        }
        series.last_unix_nanos = now_unix_nanos;
        series.changed = true;
        if let Some(context) = exemplar {
            series.exemplar = Some(proto::Exemplar {
                filtered_attributes: Vec::new(),
                time_unix_nano: now_unix_nanos,
                span_id: context.span_id.to_bytes().to_vec(),
                trace_id: context.trace_id.to_bytes().to_vec(),
                value: Some(match (instrument.kind, instrument.value_type) {
                    (InstrumentKind::Histogram { .. }, _) | (_, ValueType::Double) => {
                        proto::exemplar::Value::AsDouble(value)
                    }
                    (_, ValueType::Int) => proto::exemplar::Value::AsInt(value.round() as i64),
                }),
            });
        }
        RecordOutcome::Recorded
    }

    /// The changed series as OTLP metrics (one `Metric` per instrument,
    /// at most `max_points` data points in all), each point cumulative from
    /// `start_unix_nanos`. The returned keys are cleared from the changed
    /// set; hand them back to [`Self::mark_changed`] if the export fails.
    pub fn take_changed(
        &mut self,
        start_unix_nanos: u64,
        max_points: usize,
    ) -> (Vec<proto::Metric>, Vec<SeriesKey>) {
        let mut by_name: BTreeMap<&'static str, proto::Metric> = BTreeMap::new();
        let mut taken = Vec::new();
        for (key, series) in self.series.iter_mut() {
            if !series.changed {
                continue;
            }
            if taken.len() >= max_points.max(1) {
                break;
            }
            series.changed = false;
            taken.push(key.clone());
            let instrument = series.instrument;
            let attributes: Vec<_> = series.attributes.iter().map(Attribute::to_proto).collect();
            let exemplars: Vec<proto::Exemplar> = series.exemplar.iter().cloned().collect();
            let metric = by_name.entry(instrument.name).or_insert_with(|| proto::Metric {
                name: instrument.name.to_string(),
                description: instrument.description.to_string(),
                unit: instrument.unit.to_string(),
                data: Some(empty_data(&instrument)),
                ..Default::default()
            });
            let number = |value: f64| match instrument.value_type {
                ValueType::Int => proto::number_data_point::Value::AsInt(value.round() as i64),
                ValueType::Double => proto::number_data_point::Value::AsDouble(value),
            };
            match (&series.aggregation, metric.data.as_mut()) {
                (Aggregation::Sum(total), Some(proto::metric::Data::Sum(sum))) => {
                    sum.data_points.push(proto::NumberDataPoint {
                        attributes,
                        start_time_unix_nano: start_unix_nanos,
                        time_unix_nano: series.last_unix_nanos,
                        value: Some(number(*total)),
                        exemplars,
                        ..Default::default()
                    });
                }
                (Aggregation::Gauge(last), Some(proto::metric::Data::Gauge(gauge))) => {
                    gauge.data_points.push(proto::NumberDataPoint {
                        attributes,
                        start_time_unix_nano: start_unix_nanos,
                        time_unix_nano: series.last_unix_nanos,
                        value: Some(number(*last)),
                        exemplars,
                        ..Default::default()
                    });
                }
                (
                    Aggregation::Histogram {
                        count,
                        sum,
                        min,
                        max,
                        buckets,
                    },
                    Some(proto::metric::Data::Histogram(histogram)),
                ) => {
                    let bounds = match instrument.kind {
                        InstrumentKind::Histogram { bounds } => bounds.to_vec(),
                        _ => Vec::new(),
                    };
                    histogram.data_points.push(proto::HistogramDataPoint {
                        attributes,
                        start_time_unix_nano: start_unix_nanos,
                        time_unix_nano: series.last_unix_nanos,
                        count: *count,
                        sum: Some(*sum),
                        bucket_counts: buckets.clone(),
                        explicit_bounds: bounds,
                        min: (*count > 0).then_some(*min),
                        max: (*count > 0).then_some(*max),
                        exemplars,
                        ..Default::default()
                    });
                }
                // The data variant is created from the same instrument the
                // aggregation was, so they always agree.
                _ => {}
            }
        }
        (by_name.into_values().collect(), taken)
    }

    /// Mark `keys` changed again (their export failed), so the next export
    /// carries their cumulative values.
    pub fn mark_changed(&mut self, keys: &[SeriesKey]) {
        for key in keys {
            if let Some(series) = self.series.get_mut(key) {
                series.changed = true;
            }
        }
    }

    /// Retire the series of `instrument` with `attributes`: it is exported
    /// once more with its current value and then removed
    /// ([`Self::forget_retired`]); until then it counts against no limit.
    /// Returns whether such a series was held.
    pub fn retire(&mut self, instrument: &Instrument, attributes: &[Attribute]) -> bool {
        match self.series.get_mut(&series_key(instrument.name, attributes)) {
            Some(series) => {
                series.retiring = true;
                series.changed = true;
                true
            }
            None => false,
        }
    }

    /// Remove the retiring series among `keys` (their last export was
    /// accepted). A series recorded again since it was taken is live again
    /// and stays.
    pub fn forget_retired(&mut self, keys: &[SeriesKey]) {
        for key in keys {
            if self.series.get(key).is_some_and(|series| series.retiring && !series.changed) {
                self.series.remove(key);
            }
        }
    }

    /// Whether any series changed since its last export.
    pub fn has_changes(&self) -> bool {
        self.series.values().any(|series| series.changed)
    }
}

fn empty_data(instrument: &Instrument) -> proto::metric::Data {
    match instrument.kind {
        InstrumentKind::Counter => proto::metric::Data::Sum(proto::Sum {
            data_points: Vec::new(),
            aggregation_temporality: proto::AggregationTemporality::Cumulative as i32,
            is_monotonic: true,
        }),
        InstrumentKind::Gauge => proto::metric::Data::Gauge(proto::Gauge {
            data_points: Vec::new(),
        }),
        InstrumentKind::Histogram { .. } => proto::metric::Data::Histogram(proto::Histogram {
            data_points: Vec::new(),
            aggregation_temporality: proto::AggregationTemporality::Cumulative as i32,
        }),
    }
}

/// Number of data points across `metrics`.
pub(crate) fn point_count(metrics: &[proto::Metric]) -> u64 {
    metrics
        .iter()
        .map(|metric| match &metric.data {
            Some(proto::metric::Data::Sum(sum)) => sum.data_points.len(),
            Some(proto::metric::Data::Gauge(gauge)) => gauge.data_points.len(),
            Some(proto::metric::Data::Histogram(histogram)) => histogram.data_points.len(),
            _ => 0,
        } as u64)
        .sum()
}

#[cfg(test)]
mod tests {
    //! No mocks: aggregation and encoding over real OTLP messages.
    use super::*;

    fn attribute(key: &str, value: impl Into<crate::span::AttributeValue>) -> Attribute {
        Attribute::new(key, value)
    }

    const COUNTER: Instrument = Instrument {
        name: "test.count",
        description: "a counter",
        unit: "{item}",
        kind: InstrumentKind::Counter,
        value_type: ValueType::Int,
    };
    const HISTOGRAM: Instrument = Instrument {
        name: "test.histogram",
        description: "a histogram",
        unit: "{token}",
        kind: InstrumentKind::Histogram {
            bounds: &[1.0, 10.0, 100.0],
        },
        value_type: ValueType::Double,
    };
    const GAUGE: Instrument = Instrument {
        name: "test.gauge",
        description: "a gauge",
        unit: "1",
        kind: InstrumentKind::Gauge,
        value_type: ValueType::Double,
    };

    #[test]
    fn counters_sum_per_attribute_set_regardless_of_attribute_order() {
        let mut store = MetricStore::new(16);
        let a = || vec![attribute("k", "a"), attribute("z", 1_i64)];
        let a_reordered = vec![attribute("z", 1_i64), attribute("k", "a")];
        assert_eq!(
            store.record(&COUNTER, 2.0, a(), 10),
            RecordOutcome::Recorded
        );
        assert_eq!(
            store.record(&COUNTER, 3.0, a_reordered, 20),
            RecordOutcome::Recorded
        );
        assert_eq!(
            store.record(&COUNTER, 1.0, vec![attribute("k", "b")], 30),
            RecordOutcome::Recorded
        );
        assert_eq!(
            store.record(&COUNTER, -1.0, a(), 40),
            RecordOutcome::Rejected
        );
        let (metrics, keys) = store.take_changed(5, 100);
        assert_eq!(keys.len(), 2);
        let Some(proto::metric::Data::Sum(sum)) = &metrics[0].data else {
            panic!("counter is a Sum")
        };
        assert!(sum.is_monotonic);
        let values: Vec<_> = sum.data_points.iter().map(|p| (p.value, p.time_unix_nano)).collect();
        assert!(values.contains(&(Some(proto::number_data_point::Value::AsInt(5)), 20)));
        assert!(values.contains(&(Some(proto::number_data_point::Value::AsInt(1)), 30)));
        assert!(sum.data_points.iter().all(|p| p.start_time_unix_nano == 5));
        // Nothing changed since: nothing to export; a failed export re-marks.
        assert!(!store.has_changes());
        store.mark_changed(&keys);
        assert_eq!(store.take_changed(5, 100).1.len(), 2);
    }

    #[test]
    fn histogram_buckets_follow_otlp_explicit_bounds() {
        let mut store = MetricStore::new(16);
        for value in [0.5, 1.0, 5.0, 100.0, 1000.0] {
            store.record(&HISTOGRAM, value, Vec::new(), 1);
        }
        let (metrics, _) = store.take_changed(0, 100);
        let Some(proto::metric::Data::Histogram(histogram)) = &metrics[0].data else {
            panic!("histogram")
        };
        let point = &histogram.data_points[0];
        assert_eq!(point.bucket_counts, vec![2, 1, 1, 1]);
        assert_eq!(point.explicit_bounds, vec![1.0, 10.0, 100.0]);
        assert_eq!(point.count, 5);
        assert_eq!(point.sum, Some(1106.5));
        assert_eq!((point.min, point.max), (Some(0.5), Some(1000.0)));
    }

    #[test]
    fn exemplars_carry_the_latest_trace_of_their_series() {
        let mut store = MetricStore::new(16);
        let first = TraceContext::new_root();
        let second = TraceContext::new_root();
        store.record_with_exemplar(&HISTOGRAM, 5.0, Vec::new(), 1, Some(&first));
        store.record_with_exemplar(&HISTOGRAM, 7.0, Vec::new(), 2, Some(&second));
        store.record(&COUNTER, 1.0, Vec::new(), 3);
        let (metrics, _) = store.take_changed(0, 100);
        let histogram = metrics.iter().find(|m| m.name == "test.histogram").unwrap();
        let Some(proto::metric::Data::Histogram(histogram)) = &histogram.data else {
            panic!("histogram")
        };
        let exemplar = &histogram.data_points[0].exemplars[0];
        assert_eq!(exemplar.trace_id, second.trace_id.to_bytes().to_vec());
        assert_eq!(exemplar.span_id, second.span_id.to_bytes().to_vec());
        assert_eq!(exemplar.value, Some(proto::exemplar::Value::AsDouble(7.0)));
        let counter = metrics.iter().find(|m| m.name == "test.count").unwrap();
        let Some(proto::metric::Data::Sum(sum)) = &counter.data else {
            panic!("sum")
        };
        assert!(sum.data_points[0].exemplars.is_empty());
    }

    #[test]
    fn a_budget_holds_its_own_series_apart_from_the_shared_limit() {
        let mut store = MetricStore::new(2);
        store.set_budget("producer", 3);
        let s = |v: &str| vec![attribute("s", v)];
        // The shared limit fills up; the budget still has its own room.
        assert_eq!(
            store.record(&GAUGE, 1.0, s("a"), 1),
            RecordOutcome::Recorded
        );
        assert_eq!(
            store.record(&GAUGE, 1.0, s("b"), 1),
            RecordOutcome::Recorded
        );
        assert_eq!(
            store.record(&GAUGE, 1.0, s("c"), 1),
            RecordOutcome::DroppedSeriesLimit
        );
        for v in ["x", "y", "z"] {
            assert_eq!(
                store.record_in(Some("producer"), &GAUGE, 2.0, s(v), 1, None),
                RecordOutcome::Recorded
            );
        }
        assert_eq!(
            store.record_in(Some("producer"), &GAUGE, 2.0, s("w"), 1, None),
            RecordOutcome::DroppedSeriesLimit
        );
        // A full budget never takes the shared room, nor the reverse.
        assert_eq!(
            (store.live_series(None), store.live_series(Some("producer"))),
            (2, 3)
        );
        // Re-recording a held series is not a new one.
        assert_eq!(
            store.record_in(Some("producer"), &GAUGE, 3.0, s("x"), 2, None),
            RecordOutcome::Recorded
        );
        // A budget never set has no room.
        assert_eq!(
            store.record_in(Some("unset"), &GAUGE, 1.0, s("q"), 1, None),
            RecordOutcome::DroppedSeriesLimit
        );
    }

    #[test]
    fn a_retired_series_is_exported_once_more_then_removed() {
        let mut store = MetricStore::new(16);
        store.set_budget("producer", 1);
        let s = |v: &str| vec![attribute("s", v)];
        store.record_in(Some("producer"), &GAUGE, 0.0, s("old"), 1, None);
        let _ = store.take_changed(0, 100);
        assert!(store.retire(&GAUGE, &s("old")));
        // Retiring frees the budget's place at once.
        assert_eq!(
            store.record_in(Some("producer"), &GAUGE, 5.0, s("new"), 2, None),
            RecordOutcome::Recorded
        );
        let (metrics, keys) = store.take_changed(0, 100);
        let Some(proto::metric::Data::Gauge(gauge)) = &metrics[0].data else {
            panic!("gauge")
        };
        assert_eq!(
            gauge.data_points.len(),
            2,
            "the retired series is sent once more"
        );
        // A failed export keeps it for the next one.
        store.mark_changed(&keys);
        let (_, keys) = store.take_changed(0, 100);
        store.forget_retired(&keys);
        assert_eq!(store.len(), 1);
        assert!(!store.has_changes());
        assert!(!store.retire(&GAUGE, &s("old")));
    }

    #[test]
    fn gauges_keep_the_last_value_and_series_are_bounded() {
        let mut store = MetricStore::new(2);
        store.record(&GAUGE, 0.25, vec![attribute("s", "1")], 1);
        store.record(&GAUGE, 0.75, vec![attribute("s", "1")], 2);
        store.record(&GAUGE, 0.5, vec![attribute("s", "2")], 3);
        assert_eq!(
            store.record(&GAUGE, 0.5, vec![attribute("s", "3")], 4),
            RecordOutcome::DroppedSeriesLimit
        );
        // Another instrument kind under an existing name is refused.
        let clash = Instrument {
            kind: InstrumentKind::Counter,
            ..GAUGE
        };
        assert_eq!(
            store.record(&clash, 1.0, vec![attribute("s", "1")], 5),
            RecordOutcome::Rejected
        );
        let (metrics, _) = store.take_changed(0, 100);
        let Some(proto::metric::Data::Gauge(gauge)) = &metrics[0].data else {
            panic!("gauge")
        };
        assert_eq!(gauge.data_points.len(), 2);
        assert!(
            gauge
                .data_points
                .iter()
                .any(|p| p.value == Some(proto::number_data_point::Value::AsDouble(0.75)))
        );
    }
}
