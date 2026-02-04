// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Smoke test for the high-level AgentFS coding benchmark harness.
//!
//! Verification target (status file):
//! - `e2e_agentfs_coding_benchmark_smoke`: Runs the benchmark once and validates output schema.

#![cfg(unix)]

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf()
}

fn create_log_file(base: &Path, name: &str) -> (File, PathBuf) {
    let path = base.join(format!("{name}.log"));
    let file =
        File::create(&path).unwrap_or_else(|e| panic!("create log file {}: {e}", path.display()));
    (file, path)
}

/// Resolve the `ah` binary path (works for both nextest and cargo test).
#[allow(deprecated)]
fn cargo_bin_fallback(name: &str) -> PathBuf {
    let var = format!("CARGO_BIN_EXE_{name}");
    if let Ok(path) = std::env::var(&var) {
        return PathBuf::from(path);
    }
    let target_dir =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
            .join("debug");
    let candidates = vec![target_dir.join(name), target_dir.join("deps").join(name)];
    for path in &candidates {
        if path.exists() {
            return path.to_path_buf();
        }
    }
    assert_cmd::cargo::cargo_bin(name)
}

#[test]
fn e2e_agentfs_coding_benchmark_smoke() -> Result<()> {
    let repo_root = repo_root();
    let logs_dir = repo_root.join("tests").join("logs").join("agentfs_coding_bench_smoke");
    std::fs::create_dir_all(&logs_dir).context("create logs dir")?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("Time went backwards")
        .as_secs();
    let pid = std::process::id();
    let run_dir = logs_dir.join(format!("run_{ts}_{pid}"));
    std::fs::create_dir_all(&run_dir).context("create run dir")?;

    let script_path = repo_root.join("scripts").join("bench-agentfs-coding.sh");
    ensure!(
        script_path.exists(),
        "benchmark script missing: {}",
        script_path.display()
    );

    let ah_bin = cargo_bin_fallback("ah");
    ensure!(ah_bin.exists(), "ah binary missing: {}", ah_bin.display());

    let output_dir = run_dir.join("bench-output");
    let (log_file, log_path) = create_log_file(&run_dir, "bench_smoke");

    let status = Command::new(&script_path)
        .env("AH_BINARY", &ah_bin)
        .env("BENCH_RUST_LOG", "error")
        .arg("--runs")
        .arg("1")
        .arg("--warmup-runs")
        .arg("0")
        .arg("--fs-snapshots")
        .arg("disable")
        .arg("--run-dir")
        .arg(&output_dir)
        .arg("--")
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file.try_clone()?))
        .stderr(Stdio::from(log_file))
        .status()
        .context("run bench-agentfs-coding.sh")?;

    if !status.success() {
        let log_len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        bail!(
            "benchmark script failed: status={status}; log={} ({} bytes)",
            log_path.display(),
            log_len
        );
    }

    let summary_path = output_dir.join("summary.json");
    let results_path = output_dir.join("results.jsonl");
    ensure!(
        summary_path.exists() && results_path.exists(),
        "missing benchmark outputs: summary={} results={} (log={})",
        summary_path.display(),
        results_path.display(),
        log_path.display()
    );

    let summary_text = std::fs::read_to_string(&summary_path).context("read summary.json")?;
    let summary: Value = serde_json::from_str(&summary_text).context("parse summary.json")?;

    ensure!(
        summary.get("schema").and_then(Value::as_str) == Some("agentfs-coding-bench/summary-v1"),
        "unexpected summary schema: {} (log={})",
        summary.get("schema").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        summary.pointer("/config/provider").and_then(Value::as_str) == Some("disable"),
        "unexpected provider: {} (log={})",
        summary.pointer("/config/provider").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        summary.pointer("/config/measured_runs").and_then(Value::as_i64) == Some(1),
        "unexpected measured_runs: {} (log={})",
        summary.pointer("/config/measured_runs").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        summary.pointer("/results/measured_failures").and_then(Value::as_i64) == Some(0),
        "unexpected measured_failures: {} (log={})",
        summary.pointer("/results/measured_failures").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        summary.pointer("/results/measured_successes").and_then(Value::as_i64) == Some(1),
        "unexpected measured_successes: {} (log={})",
        summary.pointer("/results/measured_successes").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        summary.pointer("/results/duration_ms/min").and_then(Value::as_i64).is_some(),
        "summary missing duration_ms.min (log={})",
        log_path.display()
    );

    let jsonl = std::fs::read_to_string(&results_path).context("read results.jsonl")?;
    let mut runs = Vec::new();
    for (idx, line) in jsonl.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let obj: Value = serde_json::from_str(line)
            .with_context(|| format!("parse results.jsonl line {idx}"))?;
        runs.push(obj);
    }

    ensure!(
        runs.len() == 1,
        "expected 1 run record, got {} (log={})",
        runs.len(),
        log_path.display()
    );

    let run = &runs[0];
    ensure!(
        run.get("schema").and_then(Value::as_str) == Some("agentfs-coding-bench/run-v1"),
        "unexpected run schema: {} (log={})",
        run.get("schema").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        run.get("phase").and_then(Value::as_str) == Some("measure"),
        "unexpected run phase: {} (log={})",
        run.get("phase").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        run.get("exit_code").and_then(Value::as_i64) == Some(0),
        "unexpected run exit_code: {} (log={})",
        run.get("exit_code").unwrap_or(&Value::Null),
        log_path.display()
    );
    ensure!(
        run.get("duration_ms").and_then(Value::as_i64).is_some(),
        "run missing duration_ms (log={})",
        log_path.display()
    );

    let log_file_name =
        run.get("log_file").and_then(Value::as_str).context("run missing log_file")?;
    let run_log = output_dir.join(log_file_name);
    ensure!(
        run_log.exists(),
        "run log missing: {} (log={})",
        run_log.display(),
        log_path.display()
    );

    Ok(())
}
