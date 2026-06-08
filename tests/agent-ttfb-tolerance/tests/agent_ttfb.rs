// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test driver legitimately uses eprintln! for human-readable test-runner
// output (skip reasons, cache hit/miss, pass/fail summaries). The workspace
// disallowed_methods lint applies to production code only; tests reporting
// progress via stderr is the idiomatic test-binary pattern.
#![allow(clippy::disallowed_methods)]

//! Per-agent TTFB-tolerance test driver.
//!
//! For each entry in [`AGENT_REGISTRY`]:
//!
//! - If the agent binary is missing from PATH, skip with a log line.
//! - Detect the binary's version via its `version_args` + `version_regex`.
//! - Look up `(agent, version)` in the static cache
//!   ([`validated_versions::VALIDATED`]).
//!   - **Cache hit:** print a one-line confirmation and continue. Most
//!     CI runs land here in milliseconds.
//!   - **Cache miss:** run the chained-proxy probe at
//!     [`DEFAULT_MAX_TTFB_SECONDS`] (5 minutes, matching the proxy's
//!     `OVERLOAD_RETRY_BUDGET`). If the agent tolerated the hold,
//!     auto-rewrite `src/validated_versions.rs` to record the new entry
//!     and ask the developer to commit. If the agent failed, fail the
//!     test with the observed wall time and stderr so the regression is
//!     visible.

use agent_ttfb_tolerance::validated_versions::{DEFAULT_MAX_TTFB_SECONDS, Entry};
use agent_ttfb_tolerance::*;
use anyhow::{Context, Result, bail};
use std::path::PathBuf;

fn cache_source_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/validated_versions.rs")
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_ttfb_tolerance_matches_cache() -> Result<()> {
    let mut new_entries: Vec<Entry> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for spec in AGENT_REGISTRY {
        match which::which(spec.binary) {
            Ok(_) => {}
            Err(_) => {
                eprintln!(
                    "skip: {} binary not on PATH (agent not available in this environment)",
                    spec.binary
                );
                continue;
            }
        }

        let version = detect_version(spec)
            .with_context(|| format!("detecting version of {}", spec.binary))?;

        match cache_lookup(spec.name, &version) {
            CacheLookup::Hit { max_ttfb_seconds } => {
                eprintln!(
                    "cache hit: {} {} previously tolerated >= {}s TTFB",
                    spec.name, version, max_ttfb_seconds
                );
                continue;
            }
            CacheLookup::Miss => {
                eprintln!(
                    "cache miss: probing {} {} at {}s …",
                    spec.name, version, DEFAULT_MAX_TTFB_SECONDS
                );
            }
        }

        let outcome = run_probe(spec, DEFAULT_MAX_TTFB_SECONDS).await?;
        if outcome.succeeded("pong") {
            eprintln!(
                "PASS: {} {} tolerated {}s TTFB (wall={:?})",
                spec.name, version, DEFAULT_MAX_TTFB_SECONDS, outcome.wall_clock
            );
            new_entries.push(Entry {
                agent: leaked_str(spec.name),
                version: leaked_str(&version),
                max_ttfb_seconds: DEFAULT_MAX_TTFB_SECONDS,
                validated_at: leaked_str(&chrono::Utc::now().date_naive().to_string()),
            });
        } else {
            failures.push(format!(
                "FAIL: {} {} did NOT tolerate {}s TTFB\n  wall={:?}\n  exit_code={:?}\n  overload_retry_fired={}\n  stdout: {:?}\n  stderr: {:?}",
                spec.name,
                version,
                DEFAULT_MAX_TTFB_SECONDS,
                outcome.wall_clock,
                outcome.exit_code,
                outcome.overload_retry_fired,
                outcome.stdout_head,
                outcome.stderr_head
            ));
        }
    }

    if !new_entries.is_empty() {
        let cache_path = cache_source_path();
        append_to_cache_file(&cache_path, &new_entries)?;
        eprintln!(
            "\nCache updated: {}\nCommit the change to record the new validated version(s).",
            cache_path.display()
        );
    }

    if !failures.is_empty() {
        bail!("{}", failures.join("\n\n"));
    }
    Ok(())
}

/// `Entry` carries `&'static str`s because the cache is a `const` slice
/// indexed at compile time. For runtime-discovered values we leak the
/// allocation — this happens at most once per test run per new agent
/// version, which is bounded.
fn leaked_str(s: &str) -> &'static str {
    Box::leak(s.to_owned().into_boxed_str())
}
