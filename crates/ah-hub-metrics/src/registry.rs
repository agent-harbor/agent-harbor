// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A small Prometheus registry: counters, gauges and histograms in labelled
//! families, rendered in the text exposition format (version 0.0.4).
//!
//! Recording is a read-locked map lookup and an atomic add. A family's series
//! are created on first use and live for the process, so a label value must
//! come from a bounded set (a route template, an enum), never from a request.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// A monotonically increasing count.
#[derive(Debug, Default)]
pub struct Counter(AtomicU64);

impl Counter {
    pub fn inc(&self) {
        self.add(1);
    }

    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A monotonically increasing amount with a fraction, such as cumulative
/// seconds (stored as `f64` bits), rendered as a `counter`: `rate()` and
/// counter resets then work on it.
#[derive(Debug, Default)]
pub struct SecondsCounter(AtomicU64);

impl SecondsCounter {
    /// Add `amount`; a negative or not-a-number amount is ignored, so the
    /// value never decreases.
    pub fn add(&self, amount: f64) {
        if amount.is_nan() || amount <= 0.0 {
            return;
        }
        let _ = self.0.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
            Some((f64::from_bits(bits) + amount).to_bits())
        });
    }

    /// Raise the value to `total` if it is below it.
    pub fn raise_to(&self, total: f64) {
        let _ = self.0.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
            (total > f64::from_bits(bits)).then(|| total.to_bits())
        });
    }

    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// A value that goes up and down (stored as `f64` bits).
#[derive(Debug, Default)]
pub struct Gauge(AtomicU64);

impl Gauge {
    pub fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }

    pub fn add(&self, delta: f64) {
        let _ = self.0.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
            Some((f64::from_bits(bits) + delta).to_bits())
        });
    }

    pub fn inc(&self) {
        self.add(1.0);
    }

    pub fn dec(&self) {
        self.add(-1.0);
    }

    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// A histogram over fixed upper bounds (`le`), in base units.
#[derive(Debug)]
pub struct Histogram {
    bounds: &'static [f64],
    /// One slot per bound, plus the overflow (`+Inf`) slot; not cumulative.
    counts: Box<[AtomicU64]>,
    sum_bits: AtomicU64,
}

impl Histogram {
    pub fn new(bounds: &'static [f64]) -> Self {
        debug_assert!(
            bounds.windows(2).all(|w| w[0] < w[1]),
            "bounds must increase"
        );
        Self {
            bounds,
            counts: (0..=bounds.len()).map(|_| AtomicU64::new(0)).collect(),
            sum_bits: AtomicU64::new(0f64.to_bits()),
        }
    }

    pub fn observe(&self, value: f64) {
        let slot = self.bounds.partition_point(|bound| *bound < value);
        self.counts[slot].fetch_add(1, Ordering::Relaxed);
        let _ = self.sum_bits.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
            Some((f64::from_bits(bits) + value).to_bits())
        });
    }

    pub fn observe_duration(&self, duration: std::time::Duration) {
        self.observe(duration.as_secs_f64());
    }

    pub fn count(&self) -> u64 {
        self.counts.iter().map(|c| c.load(Ordering::Relaxed)).sum()
    }

    pub fn sum(&self) -> f64 {
        f64::from_bits(self.sum_bits.load(Ordering::Relaxed))
    }

    /// The cumulative count of observations `<= bound` for each bound.
    pub fn cumulative(&self) -> Vec<(f64, u64)> {
        let mut total = 0;
        self.bounds
            .iter()
            .zip(self.counts.iter())
            .map(|(bound, count)| {
                total += count.load(Ordering::Relaxed);
                (*bound, total)
            })
            .collect()
    }
}

/// What a family holds per series.
pub trait Metric: Send + Sync + 'static {
    const TYPE: &'static str;
    fn render(&self, out: &mut String, name: &str, labels: &str);
}

impl Metric for Counter {
    const TYPE: &'static str = "counter";
    fn render(&self, out: &mut String, name: &str, labels: &str) {
        let _ = writeln!(out, "{name}{} {}", braces(labels), self.get());
    }
}

impl Metric for SecondsCounter {
    const TYPE: &'static str = "counter";
    fn render(&self, out: &mut String, name: &str, labels: &str) {
        let _ = writeln!(out, "{name}{} {}", braces(labels), format_value(self.get()));
    }
}

impl Metric for Gauge {
    const TYPE: &'static str = "gauge";
    fn render(&self, out: &mut String, name: &str, labels: &str) {
        let _ = writeln!(out, "{name}{} {}", braces(labels), format_value(self.get()));
    }
}

impl Metric for Histogram {
    const TYPE: &'static str = "histogram";
    fn render(&self, out: &mut String, name: &str, labels: &str) {
        let sep = if labels.is_empty() { "" } else { "," };
        for (bound, count) in self.cumulative() {
            let _ = writeln!(
                out,
                "{name}_bucket{{{labels}{sep}le=\"{}\"}} {count}",
                format_value(bound)
            );
        }
        let count = self.count();
        let _ = writeln!(out, "{name}_bucket{{{labels}{sep}le=\"+Inf\"}} {count}");
        let _ = writeln!(
            out,
            "{name}_sum{} {}",
            braces(labels),
            format_value(self.sum())
        );
        let _ = writeln!(out, "{name}_count{} {count}", braces(labels));
    }
}

fn braces(labels: &str) -> String {
    if labels.is_empty() {
        String::new()
    } else {
        format!("{{{labels}}}")
    }
}

fn format_value(value: f64) -> String {
    if value.is_finite() && value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// Escape a label value per the exposition format.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

/// A metric name with a fixed list of label names and one series per
/// combination of label values seen.
pub struct Family<T: Metric> {
    name: &'static str,
    help: &'static str,
    label_names: &'static [&'static str],
    make: Box<dyn Fn() -> T + Send + Sync>,
    /// Keyed by the rendered label set, which also sorts the output.
    series: RwLock<BTreeMap<String, Arc<T>>>,
}

impl<T: Metric> Family<T> {
    pub fn new(
        name: &'static str,
        help: &'static str,
        label_names: &'static [&'static str],
        make: impl Fn() -> T + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            help,
            label_names,
            make: Box::new(make),
            series: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The series for `values`, given in the order of the family's label names.
    pub fn with(&self, values: &[&str]) -> Arc<T> {
        assert_eq!(
            values.len(),
            self.label_names.len(),
            "{}: label values do not match its label names",
            self.name
        );
        let key = self.key(values);
        if let Some(series) = self.series.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Arc::clone(series);
        }
        let mut series = self.series.write().unwrap_or_else(|e| e.into_inner());
        Arc::clone(series.entry(key).or_insert_with(|| Arc::new((self.make)())))
    }

    /// The series for `values` if it was ever recorded.
    pub fn get(&self, values: &[&str]) -> Option<Arc<T>> {
        let key = self.key(values);
        self.series.read().unwrap_or_else(|e| e.into_inner()).get(&key).cloned()
    }

    /// Removes the series for `values`, so the family no longer renders it;
    /// `true` when there was one. For a series whose value has become unknown,
    /// which must be absent rather than read a stale value or 0 (the fleet
    /// balance's supplies, FBAL-M4, choice of 2026-12-15). A caller that
    /// still holds the series from [`Self::with`] writes to a detached copy;
    /// the next [`Self::with`] starts a new one.
    pub fn remove(&self, values: &[&str]) -> bool {
        let key = self.key(values);
        self.series.write().unwrap_or_else(|e| e.into_inner()).remove(&key).is_some()
    }

    fn key(&self, values: &[&str]) -> String {
        let mut key = String::new();
        for (i, (name, value)) in self.label_names.iter().zip(values).enumerate() {
            if i > 0 {
                key.push(',');
            }
            let _ = write!(key, "{name}=\"{}\"", escape(value));
        }
        key
    }

    pub fn render(&self, out: &mut String) {
        let series = self.series.read().unwrap_or_else(|e| e.into_inner());
        if series.is_empty() {
            return;
        }
        let _ = writeln!(out, "# HELP {} {}", self.name, self.help);
        let _ = writeln!(out, "# TYPE {} {}", self.name, T::TYPE);
        for (labels, metric) in series.iter() {
            metric.render(out, self.name, labels);
        }
    }
}

impl Family<Gauge> {
    /// Sets every series recorded so far to 0. The family keeps its series
    /// (nothing removes one), so a writer that sets the current values after
    /// a reset leaves the series it no longer sets at 0 rather than at a
    /// stale value: the fleet balance's gauges, whose pools come and go.
    pub fn reset(&self) {
        for series in self.series.read().unwrap_or_else(|e| e.into_inner()).values() {
            series.set(0.0);
        }
    }
}

/// Anything the registry can render.
pub trait Render: Send + Sync {
    fn render(&self, out: &mut String);
}

impl<T: Metric> Render for Family<T> {
    fn render(&self, out: &mut String) {
        Family::render(self, out)
    }
}

type Collector = Box<dyn Fn() + Send + Sync>;

/// Callbacks run before each render, to sample gauges whose value lives
/// elsewhere (pool occupancy, runtime counters).
#[derive(Default)]
pub struct Collectors {
    collectors: Mutex<Vec<(String, Collector)>>,
}

impl Collectors {
    /// Register (or replace, by `key`) a collector. Keyed so a component that
    /// is constructed again (a test, a restarted server) does not add a second.
    pub fn register(&self, key: impl Into<String>, collector: impl Fn() + Send + Sync + 'static) {
        let key = key.into();
        let mut collectors = self.collectors.lock().unwrap_or_else(|e| e.into_inner());
        collectors.retain(|(existing, _)| *existing != key);
        collectors.push((key, Box::new(collector)));
    }

    pub fn run(&self) {
        let collectors = self.collectors.lock().unwrap_or_else(|e| e.into_inner());
        for (_, collect) in collectors.iter() {
            collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_renders_cumulative_buckets_sum_and_count() {
        static BOUNDS: &[f64] = &[0.005, 0.01, 0.1];
        let family = Family::new("x_seconds", "help", &["route"], || Histogram::new(BOUNDS));
        let h = family.with(&["/a/{id}"]);
        h.observe(0.001);
        h.observe(0.005);
        h.observe(0.05);
        h.observe(3.0);
        let mut out = String::new();
        family.render(&mut out);
        assert!(out.contains("# TYPE x_seconds histogram\n"), "{out}");
        assert!(
            out.contains("x_seconds_bucket{route=\"/a/{id}\",le=\"0.005\"} 2\n"),
            "{out}"
        );
        assert!(
            out.contains("x_seconds_bucket{route=\"/a/{id}\",le=\"0.01\"} 2\n"),
            "{out}"
        );
        assert!(
            out.contains("x_seconds_bucket{route=\"/a/{id}\",le=\"0.1\"} 3\n"),
            "{out}"
        );
        assert!(
            out.contains("x_seconds_bucket{route=\"/a/{id}\",le=\"+Inf\"} 4\n"),
            "{out}"
        );
        assert!(
            out.contains("x_seconds_count{route=\"/a/{id}\"} 4\n"),
            "{out}"
        );
        assert!(
            out.contains("x_seconds_sum{route=\"/a/{id}\"} 3.056"),
            "{out}"
        );
    }

    #[test]
    fn label_values_are_escaped_and_series_reused() {
        let family = Family::new("c_total", "help", &["a", "b"], Counter::default);
        family.with(&["x\"y", "1"]).inc();
        family.with(&["x\"y", "1"]).add(2);
        let mut out = String::new();
        family.render(&mut out);
        assert!(out.contains("c_total{a=\"x\\\"y\",b=\"1\"} 3\n"), "{out}");
    }

    #[test]
    fn unlabelled_gauge_and_empty_family() {
        let gauge = Family::new("g", "help", &[], Gauge::default);
        let empty = Family::new("e_total", "help", &[], Counter::default);
        gauge.with(&[]).set(2.5);
        let mut out = String::new();
        gauge.render(&mut out);
        empty.render(&mut out);
        assert_eq!(out, "# HELP g help\n# TYPE g gauge\ng 2.5\n");
    }

    /// Cumulative seconds render as a counter and never decrease: raised to a
    /// lower total, or given a negative amount, the value stays.
    #[test]
    fn a_seconds_counter_only_grows_and_renders_as_a_counter() {
        let seconds = Family::new("s_seconds_total", "help", &[], SecondsCounter::default);
        let series = seconds.with(&[]);
        series.raise_to(1.5);
        series.raise_to(1.0);
        series.add(-3.0);
        series.add(f64::NAN);
        series.add(0.25);
        assert_eq!(series.get(), 1.75);
        let mut out = String::new();
        seconds.render(&mut out);
        assert_eq!(
            out,
            "# HELP s_seconds_total help\n# TYPE s_seconds_total counter\ns_seconds_total 1.75\n"
        );
    }

    /// A reset zeroes every series a gauge family recorded, and a series set
    /// after it reads its new value: a pool that disappears reads 0, not its
    /// last value (FBAL-M4).
    #[test]
    fn a_gauge_family_reset_zeroes_every_series() {
        let family = Family::new("g", "help", &["pool"], Gauge::default);
        family.with(&["any"]).set(4.0);
        family.with(&["macos"]).set(2.0);
        family.reset();
        family.with(&["any"]).set(5.0);
        let mut out = String::new();
        family.render(&mut out);
        assert_eq!(
            out,
            "# HELP g help\n# TYPE g gauge\ng{pool=\"any\"} 5\ng{pool=\"macos\"} 0\n"
        );
    }

    /// A removed series is no longer rendered, the others are; removing one
    /// that is not there reports it; a family whose last series is removed
    /// renders nothing, and a later write starts the series afresh.
    #[test]
    fn a_removed_series_is_absent_from_the_render() {
        let family = Family::new("g", "help", &["pool"], Gauge::default);
        family.with(&["any"]).set(4.0);
        family.with(&["macos"]).set(2.0);
        assert!(family.remove(&["macos"]));
        assert!(!family.remove(&["macos"]));
        let mut out = String::new();
        family.render(&mut out);
        assert_eq!(out, "# HELP g help\n# TYPE g gauge\ng{pool=\"any\"} 4\n");
        assert!(family.remove(&["any"]));
        let mut out = String::new();
        family.render(&mut out);
        assert_eq!(out, "");
        family.with(&["macos"]).set(1.0);
        let mut out = String::new();
        family.render(&mut out);
        assert_eq!(out, "# HELP g help\n# TYPE g gauge\ng{pool=\"macos\"} 1\n");
    }
}
