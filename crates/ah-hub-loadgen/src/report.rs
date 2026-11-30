// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The run's report: percentiles per target against HPA-AREQ2, and the
//! whole-hub samples.

use std::fmt::Write as _;

use serde::Serialize;

use crate::Args;
use crate::proc_sample::CLOCK_TICKS_PER_SEC;
use crate::workload::{Outcome, target};

/// HPA-AREQ2's proposed p99 target per measured path, in milliseconds.
/// Paths the spec does not name have none.
fn p99_target_ms(name: &str) -> Option<f64> {
    match name {
        target::APPEND => Some(10.0),
        target::FANOUT => Some(20.0),
        target::FOLLOW_FIRST_EVENT => Some(50.0),
        target::LOAD_RECENT => Some(100.0),
        target::LOAD_GET_SESSION => Some(100.0),
        target::LIST_RUNNING => Some(20.0),
        target::LIST_SIDEBAR | target::LIST_PAGE => Some(100.0),
        target::INBOX => Some(50.0),
        target::WATCH_FIRST_FRAME => Some(50.0),
        // Not an HPA-AREQ2 target; listed against the inbox's, the nearest
        // polled read.
        target::ACCOUNT_LIMITS => Some(50.0),
        target::ACCOUNT_LIMITS_EVENTS_FIRST => Some(50.0),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
pub struct PathStats {
    pub name: String,
    pub count: usize,
    pub errors: u64,
    /// Measured requests still in flight when the run's drain ended,
    /// included in the percentiles at their elapsed time (a lower bound).
    pub incomplete: u64,
    /// Measured requests that hit the client's request timeout, included in
    /// the percentiles at their elapsed time. Not errors: the hub was too
    /// slow, which is what the harness measures (treat like `incomplete`).
    pub timed_out: u64,
    /// Failed requests (counted in `errors`) by cause: an HTTP status code,
    /// or `connection` for a request that got no response.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub errors_by_status: std::collections::BTreeMap<String, u64>,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub p999_ms: f64,
    pub max_ms: f64,
    pub p99_target_ms: Option<f64>,
    pub meets_p99_target: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct HubStats {
    pub cpu_cores: Option<f64>,
    pub read_syscall_mb_per_s: Option<f64>,
    pub disk_read_mb_per_s: Option<f64>,
    pub ingested_kb_per_s: f64,
    pub read_bytes_per_ingested_byte: Option<f64>,
    pub max_rss_mb: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub generated_at: String,
    pub workload: serde_json::Value,
    pub measured_secs: f64,
    pub paths: Vec<PathStats>,
    pub hub: HubStats,
}

/// The value at quantile `q` of sorted `v` (nearest rank).
fn quantile(v: &[u64], q: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    let rank = ((q * v.len() as f64).ceil() as usize).clamp(1, v.len());
    v[rank - 1]
}

impl Report {
    pub fn build(args: &Args, outcome: Outcome) -> Self {
        let mut names: Vec<&'static str> = outcome
            .samples
            .keys()
            .chain(outcome.errors.keys())
            .chain(outcome.timed_out.keys())
            .copied()
            .chain(target::ALL.iter().copied())
            .collect();
        names.sort_unstable();
        names.dedup();
        let paths = names
            .into_iter()
            .map(|name| {
                let mut v = outcome.samples.get(name).cloned().unwrap_or_default();
                v.sort_unstable();
                let ms = |micros: u64| micros as f64 / 1000.0;
                let p99_ms = ms(quantile(&v, 0.99));
                let target = p99_target_ms(name);
                PathStats {
                    name: name.to_string(),
                    count: v.len(),
                    errors: outcome.errors.get(name).copied().unwrap_or(0),
                    incomplete: outcome.incomplete.get(name).copied().unwrap_or(0),
                    timed_out: outcome.timed_out.get(name).copied().unwrap_or(0),
                    errors_by_status: outcome
                        .errors_by_status
                        .get(name)
                        .cloned()
                        .unwrap_or_default(),
                    p50_ms: ms(quantile(&v, 0.50)),
                    p99_ms,
                    p999_ms: ms(quantile(&v, 0.999)),
                    max_ms: ms(v.last().copied().unwrap_or(0)),
                    p99_target_ms: target,
                    meets_p99_target: target.filter(|_| !v.is_empty()).map(|t| p99_ms <= t),
                }
            })
            .collect();

        let secs = outcome.measured.as_secs_f64().max(1e-9);
        let delta = outcome.proc_start.zip(outcome.proc_end);
        let rchar = delta.and_then(|(a, b)| Some(b.rchar?.saturating_sub(a.rchar?)));
        let disk = delta.and_then(|(a, b)| Some(b.read_bytes?.saturating_sub(a.read_bytes?)));
        let hub = HubStats {
            cpu_cores: delta.map(|(a, b)| {
                (b.cpu_ticks.saturating_sub(a.cpu_ticks)) as f64 / CLOCK_TICKS_PER_SEC / secs
            }),
            read_syscall_mb_per_s: rchar.map(|r| r as f64 / 1e6 / secs),
            disk_read_mb_per_s: disk.map(|r| r as f64 / 1e6 / secs),
            ingested_kb_per_s: outcome.ingested_bytes as f64 / 1024.0 / secs,
            read_bytes_per_ingested_byte: rchar
                .filter(|_| outcome.ingested_bytes > 0)
                .map(|r| r as f64 / outcome.ingested_bytes as f64),
            max_rss_mb: (outcome.max_rss_kb > 0).then(|| outcome.max_rss_kb as f64 / 1024.0),
        };
        let mut workload = serde_json::json!({
            "scale": args.scale,
            "historical": args.historical_count(),
            "active": args.active,
            "appending": args.appending,
            "ingest_bytes_per_sec": args.ingest_bytes_per_sec,
            "big_recording_mb": args.big_recording_mb,
            "followers": args.followers,
            "late_joiners_per_min": args.late_joiners_per_min,
            "webui_clients": args.webui_clients,
            "watch_cards": args.watch_cards,
            "cli_pollers": args.cli_pollers,
            "scheduler_pollers": args.scheduler_pollers,
            // The account-limits traffic actually run: zero without a data
            // credential, whatever was asked for.
            "wrappers": outcome.wrappers_run.0,
            "wrapper_streams": outcome.wrappers_run.1,
            "data_credential": outcome.data_credential,
            "upload_shape": match args.upload_shape {
                crate::UploadShape::Daemon => "daemon",
                crate::UploadShape::InVm => "in-vm",
            },
            "fresh_appending": args.fresh_appending,
            "warmup_secs": args.warmup_secs,
        });
        // Only non-default options (ended-session cards, a herd model) are
        // named, so the default workload (and the CI gate's stored baseline)
        // is unchanged.
        if args.resume_follow_cursors.is_some() {
            workload["follow_cursors"] = serde_json::Value::from("resumed");
        }
        if args.watch_ended_cards != 0 {
            workload["watch_ended_cards"] = serde_json::Value::from(args.watch_ended_cards);
        }
        if args.wrapper_herd != crate::WrapperHerd::Spread {
            workload["wrapper_herd"] = serde_json::Value::from(args.wrapper_herd.as_str());
        }
        Self {
            generated_at: chrono::Utc::now().to_rfc3339(),
            workload,
            measured_secs: secs,
            paths,
            hub,
        }
    }

    /// A plain-text table for the terminal and commit messages.
    pub fn table(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{:<22} {:>7} {:>6} {:>6} {:>10} {:>10} {:>10} {:>10} {:>10}  meets  tmout",
            "path", "count", "errors", "incmpl", "p50 ms", "p99 ms", "p99.9 ms", "max ms", "target"
        );
        for p in &self.paths {
            let _ = writeln!(
                out,
                "{:<22} {:>7} {:>6} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>10}  {:<5}  {}",
                p.name,
                p.count,
                p.errors,
                p.incomplete,
                p.p50_ms,
                p.p99_ms,
                p.p999_ms,
                p.max_ms,
                p.p99_target_ms.map(|t| format!("{t:.0}")).unwrap_or_else(|| "-".into()),
                match p.meets_p99_target {
                    Some(true) => "yes",
                    Some(false) => "NO",
                    None => "-",
                },
                p.timed_out
            );
        }
        let opt = |v: Option<f64>, unit: &str| {
            v.map(|v| format!("{v:.2}{unit}")).unwrap_or_else(|| "n/a".into())
        };
        let _ = writeln!(
            out,
            "\nhub: cpu {} cores, read syscalls {}, disk reads {}, ingest {:.1} KB/s, read/ingest {}, max RSS {}",
            opt(self.hub.cpu_cores, ""),
            opt(self.hub.read_syscall_mb_per_s, " MB/s"),
            opt(self.hub.disk_read_mb_per_s, " MB/s"),
            self.hub.ingested_kb_per_s,
            opt(self.hub.read_bytes_per_ingested_byte, "x"),
            opt(self.hub.max_rss_mb, " MB"),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantile_is_nearest_rank() {
        let v: Vec<u64> = (1..=100).collect();
        assert_eq!(quantile(&v, 0.5), 50);
        assert_eq!(quantile(&v, 0.99), 99);
        assert_eq!(quantile(&v, 0.999), 100);
        assert_eq!(quantile(&[], 0.5), 0);
    }
}
