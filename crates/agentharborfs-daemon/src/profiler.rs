// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lightweight per-request-type timing aggregator for the daemon
//! dispatch loop.
//!
//! ## What this is
//!
//! Process-wide counters keyed by `Request` variant name (e.g. `Stat`,
//! `FdOpen`, `Mkdir`) that record `(count, total_ns, max_ns)`.  The
//! dispatch loop bumps the relevant counter on every request it
//! handles; the daemon dumps a summary table to the log on shutdown
//! (and on demand via the `dump_to_log` entry point).
//!
//! ## Why this exists
//!
//! Bench-nim's `sandbox-agentharborfs-interpose` cells run ~1.9× slower
//! than `vanilla` even when bench-nim's `sandbox-agentharborfs-fuse` cell
//! sits at 1.0×.  The two go through completely different code
//! paths: FUSE/WinFsp via the in-process FsCore + a single
//! kernel↔user dispatch per syscall; interpose via the
//! agentharborfs-interpose-shim DLL → named-pipe IPC → agentharborfs-daemon →
//! FsCore.  The 0.9× gap therefore lives in the IPC path (named
//! pipe + (de)serialisation + daemon dispatch) or in the shim hook
//! itself — *not* in FsCore (which the WinFsp cell exercises with no
//! IPC overhead at all).
//!
//! This aggregator measures the **daemon-side handler time only**:
//! the wall-clock from "request decoded" to "response sent" for each
//! op type.  Compare against the bench's total wall-clock to estimate
//! how much of the interpose overhead is daemon work vs. IPC + shim
//! overhead.
//!
//! If `sum(handler_total_ns) ≪ bench_overhead_ns` then the daemon
//! itself isn't the bottleneck; the named-pipe round-trip and shim
//! hook are.  That points optimisation work at IPC batching, shared
//! memory, or replacing named-pipes with ALPC / IoRing.
//!
//! ## Overhead
//!
//! Per request: one `Instant::now()` × 2 (~30 ns each on modern
//! Windows), one `format!("{:?}", req)` for the variant name (one
//! allocation, ~µs), one mutex acquisition + hash-map upsert (~µs).
//! Total: a few µs per request.  Acceptable for diagnostic runs;
//! disable in production via `AGENTHARBORFS_DAEMON_PROFILE=0`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Default, Clone, Copy)]
struct OpStats {
    count: u64,
    total_ns: u64,
    max_ns: u64,
}

static STATS: OnceLock<Mutex<HashMap<String, OpStats>>> = OnceLock::new();

fn map() -> &'static Mutex<HashMap<String, OpStats>> {
    STATS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return whether profiling is enabled.  Default: on.  Disable with
/// `AGENTHARBORFS_DAEMON_PROFILE=0` to drop the few-µs per-request
/// overhead in production.
pub fn enabled() -> bool {
    // Cache the env-var check after first read so we don't pay
    // getenv every request.
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| match std::env::var("AGENTHARBORFS_DAEMON_PROFILE") {
        Ok(v) => !matches!(v.as_str(), "0" | "false" | "no" | "off"),
        Err(_) => true,
    })
}

/// Extract a short variant name from a `Debug`-formatted `Request`.
/// E.g. `Request::Stat((1, StatRequest{...}))` → `"Stat"`.  One
/// allocation per call; acceptable for diagnostic profiling.
pub fn variant_name<T: std::fmt::Debug>(value: &T) -> String {
    let s = format!("{:?}", value);
    // Format is typically `Variant(...)` or `Variant { ... }`.  Take
    // up to the first delimiter.
    let end = s.find(['(', '{', ' ']).unwrap_or(s.len());
    s[..end].to_string()
}

/// Record a single handler invocation.
pub fn record(op_name: String, duration: Duration) {
    if !enabled() {
        return;
    }
    let ns = duration.as_nanos().min(u64::MAX as u128) as u64;
    let total_count = {
        let mut m = map().lock().unwrap();
        let entry = m.entry(op_name).or_default();
        entry.count += 1;
        entry.total_ns = entry.total_ns.saturating_add(ns);
        if ns > entry.max_ns {
            entry.max_ns = ns;
        }
        m.values().map(|s| s.count).sum::<u64>()
    };

    // Rate-limited side-channel dump to a known file so the data
    // survives a `TerminateProcess` kill (the Windows interpose path
    // currently doesn't gracefully signal the daemon — see
    // `ah-cli::sandbox::WindowsInterposeDaemon::drop`).  Every 32
    // requests we rewrite the file with the current aggregates.  The
    // file is at `<TEMP>/agentharborfs-daemon-profile.txt` so the bench
    // harness (or a human) can read it after the daemon dies.  The
    // threshold is small enough that even a short `ah agent sandbox`
    // invocation (which issues ~50-100 requests for trivial commands)
    // produces a populated file.
    if total_count.is_multiple_of(32) {
        dump_to_file_quiet();
    }
}

/// Public wrapper for `dump_to_file_quiet` so the dispatch loop can
/// force a final flush at connection close.  Idempotent.
pub fn dump_to_file() {
    if !enabled() {
        return;
    }
    dump_to_file_quiet();
}

/// Dump the aggregate table to a file in `std::env::temp_dir()`.
/// Path: `<TEMP>/agentharborfs-daemon-profile.txt`.  Best-effort — errors
/// are swallowed because this is purely diagnostic.  Override the
/// path with the `AGENTHARBORFS_DAEMON_PROFILE_FILE` env var.
fn dump_to_file_quiet() {
    let path = match std::env::var("AGENTHARBORFS_DAEMON_PROFILE_FILE") {
        Ok(p) => std::path::PathBuf::from(p),
        Err(_) => std::env::temp_dir().join("agentharborfs-daemon-profile.txt"),
    };
    let mut s = String::new();
    {
        let m = map().lock().unwrap();
        let mut rows: Vec<(String, OpStats)> = m.iter().map(|(k, v)| (k.clone(), *v)).collect();
        rows.sort_by(|a, b| b.1.total_ns.cmp(&a.1.total_ns));
        let grand_total_ns: u64 = rows.iter().map(|(_, s)| s.total_ns).sum();
        let grand_total_count: u64 = rows.iter().map(|(_, s)| s.count).sum();

        use std::fmt::Write;
        let _ = writeln!(
            s,
            "=== agentharborfs-daemon profiler ({} requests, {} ms total handler time) ===",
            grand_total_count,
            grand_total_ns / 1_000_000,
        );
        let _ = writeln!(
            s,
            "{:<32} {:>10} {:>12} {:>10} {:>10} {:>7}",
            "op", "count", "total_ms", "avg_us", "max_us", "pct"
        );
        for (name, st) in &rows {
            let avg_us = if st.count > 0 {
                st.total_ns / st.count / 1_000
            } else {
                0
            };
            let pct = if grand_total_ns > 0 {
                (st.total_ns as f64 / grand_total_ns as f64) * 100.0
            } else {
                0.0
            };
            let _ = writeln!(
                s,
                "{:<32} {:>10} {:>12} {:>10} {:>10} {:>6.1}%",
                name,
                st.count,
                st.total_ns / 1_000_000,
                avg_us,
                st.max_ns / 1_000,
                pct,
            );
        }
    }
    let _ = std::fs::write(&path, s);
}

/// Dump the aggregated stats to the tracing log, sorted by total time
/// descending.  Includes a grand-total row so callers can quickly see
/// what fraction of the daemon's wall-clock went to each op type.
pub fn dump_to_log() {
    if !enabled() {
        return;
    }
    let m = map().lock().unwrap();
    if m.is_empty() {
        tracing::info!("agentharborfs-daemon profiler: no requests recorded");
        return;
    }
    let mut rows: Vec<(String, OpStats)> = m.iter().map(|(k, v)| (k.clone(), *v)).collect();
    rows.sort_by(|a, b| b.1.total_ns.cmp(&a.1.total_ns));

    let grand_total_ns: u64 = rows.iter().map(|(_, s)| s.total_ns).sum();
    let grand_total_count: u64 = rows.iter().map(|(_, s)| s.count).sum();

    tracing::info!(
        "=== agentharborfs-daemon profiler ({} requests, {} ms total handler time) ===",
        grand_total_count,
        grand_total_ns / 1_000_000,
    );
    tracing::info!(
        "{:<32} {:>10} {:>12} {:>10} {:>10} {:>7}",
        "op",
        "count",
        "total_ms",
        "avg_us",
        "max_us",
        "pct"
    );
    for (name, s) in &rows {
        let avg_us = if s.count > 0 {
            s.total_ns / s.count / 1_000
        } else {
            0
        };
        let pct = if grand_total_ns > 0 {
            (s.total_ns as f64 / grand_total_ns as f64) * 100.0
        } else {
            0.0
        };
        tracing::info!(
            "{:<32} {:>10} {:>12} {:>10} {:>10} {:>6.1}%",
            name,
            s.count,
            s.total_ns / 1_000_000,
            avg_us,
            s.max_ns / 1_000,
            pct,
        );
    }
}

/// Reset all counters.  Useful between phases of a long-running
/// benchmark.
#[allow(dead_code)] // Hook for future cross-phase analysis
pub fn reset() {
    map().lock().unwrap().clear();
}
