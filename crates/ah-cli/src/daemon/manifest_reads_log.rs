// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's periodic line on its built-in manifest reads (Hub Hot-Path
//! Performance A1): every configuration resolution discovers the built-in
//! Extensions, and their parsed manifests are reused while their texts stay
//! the same ([`ah_extensions::builtin::manifest_cache_counts`]). The line
//! states how many reads were served parsed (`hits`) and how many parsed a
//! text (`misses`) since the daemon started, so a running daemon shows the
//! cache working: misses stay near the number of built-ins while hits grow
//! with every resolution.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_extensions::builtin::{ManifestCacheCounts, manifest_cache_counts};

/// How often the counts are logged, when they changed.
pub const PERIOD: Duration = Duration::from_secs(600);

static STARTED: AtomicBool = AtomicBool::new(false);

/// Start the periodic line, once per process; later calls do nothing.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async {
        let mut last = ManifestCacheCounts::default();
        loop {
            tokio::time::sleep(PERIOD).await;
            last = log_if_changed(last, manifest_cache_counts());
        }
    });
}

/// Log `now` when it differs from `last`; the counts to compare next time.
fn log_if_changed(last: ManifestCacheCounts, now: ManifestCacheCounts) -> ManifestCacheCounts {
    if now != last {
        tracing::info!(
            target: "ah_hub_perf",
            hits = now.hits,
            misses = now.misses,
            "built-in manifest reads since the start"
        );
    }
    now
}
