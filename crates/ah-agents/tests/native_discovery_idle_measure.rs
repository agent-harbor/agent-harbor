// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Measures what idle native-session discovery costs against a real Claude
//! Code config directory (`specs/AHR-Event-Fusion.md` § "Discovery
//! wakeups"). It is a measurement, not a gate: it is ignored by default, and
//! the gate is `idle_discovery_*` in `session_watchers::recorder_ingest`.
//!
//! It starts `AH_MEASURE_WATCHERS` (default 8) recorder session watchers on
//! `AH_MEASURE_CLAUDE_CONFIG_DIR` (read only: discovery never writes into a
//! native home), each for its own temporary workspace, so none of them ever
//! finds a session of its own and every one stays idle, as a recorder whose
//! agent waits for input does. After a warm-up it samples this process's CPU
//! time and read syscalls for `AH_MEASURE_SECS` (default 30) seconds and
//! prints them. Run it with
//! `cargo nextest run -p ah-agents --test native_discovery_idle_measure
//!  --run-ignored only --no-capture`.
//!
//! No mock: the watchers, the config directory and the kernel counters are
//! the real ones.

#![cfg(target_os = "linux")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_agents::session_watchers::recorder_ingest::{
    prepare_recorder_session_watcher, spawn_recorder_session_watcher,
};
use ah_core::observed_events::AgentType;

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
}

/// This process's user plus system CPU time.
fn process_cpu() -> Duration {
    // SAFETY: `getrusage` writes into the zeroed struct it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let time = |tv: libc::timeval| {
        Duration::from_secs(tv.tv_sec as u64) + Duration::from_micros(tv.tv_usec as u64)
    };
    time(usage.ru_utime) + time(usage.ru_stime)
}

/// This process's read syscalls (`syscr` in `/proc/self/io`), where known.
fn read_syscalls() -> Option<u64> {
    std::fs::read_to_string("/proc/self/io")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("syscr: ")?.trim().parse().ok())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// A measurement's result is its printed line, read by whoever runs it with
// `--no-capture`; it is never part of a gated run (ignored by default).
#[allow(clippy::disallowed_methods)]
#[ignore = "measurement against a real Claude config directory; see the module docs"]
async fn measure_idle_claude_discovery() {
    let Ok(config_dir) = std::env::var("AH_MEASURE_CLAUDE_CONFIG_DIR") else {
        eprintln!("AH_MEASURE_CLAUDE_CONFIG_DIR is not set; nothing measured");
        return;
    };
    let watchers = env_number("AH_MEASURE_WATCHERS", 8);
    let seconds = env_number("AH_MEASURE_SECS", 30);
    let temp = tempfile::TempDir::new().expect("temporary workspaces");
    let stop = Arc::new(AtomicBool::new(false));
    let mut receivers = Vec::new();
    for index in 0..watchers {
        let workspace = temp.path().join(format!("workspace-{index}"));
        std::fs::create_dir_all(&workspace).expect("workspace");
        let env = vec![("CLAUDE_CONFIG_DIR".to_owned(), config_dir.clone())];
        let plan = prepare_recorder_session_watcher(&AgentType::ClaudeCode, &env, &workspace)
            .expect("prepare the watch plan")
            .with_agent_pid(Some(std::process::id()));
        receivers.push(
            spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, Arc::clone(&stop))
                .expect("Claude Code has a recorder watcher"),
        );
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (cpu_before, reads_before, started) = (process_cpu(), read_syscalls(), Instant::now());
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let (cpu_after, reads_after, elapsed) = (process_cpu(), read_syscalls(), started.elapsed());
    stop.store(true, Ordering::Relaxed);
    let cpu = cpu_after.saturating_sub(cpu_before);
    let reads = reads_after
        .zip(reads_before)
        .map(|(after, before)| after.saturating_sub(before));
    println!(
        "MEASURE watchers={watchers} seconds={:.1} cpu_ms={} cpu_pct_of_one_core={:.2} \
         read_syscalls={reads:?} per_watcher_cpu_ms_per_s={:.3}",
        elapsed.as_secs_f64(),
        cpu.as_millis(),
        100.0 * cpu.as_secs_f64() / elapsed.as_secs_f64(),
        cpu.as_secs_f64() * 1000.0 / elapsed.as_secs_f64() / watchers as f64,
    );
    drop(receivers);
}
