// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RA-M4 (AD-AREQ9, R6): an idle control endpoint wakes on events, not on a
//! timer. Its accept thread blocks on the listener and a wake descriptor, so
//! with no client connected it is never scheduled, and dropping the endpoint
//! still ends it at once.
//!
//! This is its own test binary so no other test's threads share the process.

#![cfg(target_os = "linux")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_background_proc::control::{BackgroundControl, ControlAnswer, ControlEndpoint, ControlOp};

struct Silent;

impl BackgroundControl for Silent {
    fn answer(&self, _op: ControlOp) -> ControlAnswer {
        ControlAnswer::Refused {
            message: "not used".to_string(),
        }
    }
}

/// Context switches (voluntary + involuntary) of every thread of this process
/// whose name starts with `prefix`.
fn switches_of(prefix: &str) -> (usize, u64) {
    let mut threads = 0;
    let mut switches = 0;
    for entry in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        if !comm.trim().starts_with(prefix) {
            continue;
        }
        threads += 1;
        let status = std::fs::read_to_string(entry.path().join("status")).unwrap_or_default();
        for line in status.lines() {
            if line.starts_with("voluntary_ctxt_switches")
                || line.starts_with("nonvoluntary_ctxt_switches")
            {
                switches +=
                    line.split_whitespace().nth(1).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
            }
        }
    }
    (threads, switches)
}

#[test]
fn an_idle_control_endpoint_is_never_scheduled_and_drops_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = ControlEndpoint::bind_in(dir.path(), "ses_idle", Arc::new(Silent)).unwrap();
    // `comm` is cut to 15 bytes: "ah-background-c".
    let prefix = "ah-background-c";
    std::thread::sleep(Duration::from_millis(200));
    let (threads, before) = switches_of(prefix);
    assert_eq!(threads, 1, "one accept thread");

    std::thread::sleep(Duration::from_millis(2000));
    let (_, after) = switches_of(prefix);
    // The 250 ms poll timeout made this 8 in 2 s.
    assert!(
        after - before <= 1,
        "an idle accept thread was scheduled {} times in 2 s",
        after - before
    );

    let started = Instant::now();
    drop(endpoint);
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "dropping the endpoint took {:?}",
        started.elapsed()
    );
}
