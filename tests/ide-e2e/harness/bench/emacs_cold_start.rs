// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The daemon-backed bench test below requires `ah daemon serve`, which is
// currently Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on
// `#[cfg(unix)]`); only that test is gated so the `support` unit tests in this
// bench binary still run on Windows.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

mod support;

use std::time::Duration;

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde::Serialize;
use serde_json::json;

use support::{
    EditorBenchSample, append_jsonl, cold_start_config, command_with_editor_env, distribution,
    environment_metadata, extract_marked_json, fixture_path, make_paths, measure_idle_cpu,
    print_bench_result, repo_root, run_logged_command, sample_timeout, warning_only_budget,
    write_summary,
};

#[derive(Debug, Serialize)]
struct ColdStartSummary {
    benchmark: String,
    editor: String,
    config: support::BenchConfig,
    environment: support::EnvMetadata,
    idle_cpu: support::IdleCpuSample,
    distribution: support::Distribution,
    budget: support::WarningOnlyBudget,
    samples: Vec<EditorBenchSample>,
}

#[cfg(unix)]
#[tokio::test]
async fn bench_emacs_cold_start() -> Result<()> {
    let config = cold_start_config("emacs");
    let paths = make_paths(&config.output_dir, "bench_emacs_cold_start")?;
    let mut harness = ScenarioHarness::start(fixture_path("m1_macro_empty.yaml")).await?;
    harness.health_check().await?;

    let idle_cpu = measure_idle_cpu(harness.daemon_pid(), Duration::from_secs(2)).await;
    let mut samples = Vec::with_capacity(config.samples);
    for index in 0..config.samples {
        let sample = run_emacs_sample(&harness, index, &paths.log_file, sample_timeout(&config))
            .await
            .with_context(|| format!("running Emacs cold-start sample {index}"))?;
        append_jsonl(&paths.samples_jsonl, &sample)?;
        samples.push(sample);
    }

    let values: Vec<f64> = samples.iter().map(|sample| sample.load_to_first_paint_ms).collect();
    let distribution = distribution(&values)?;
    let budget = warning_only_budget(
        "load_to_first_paint.p95_ms",
        config.warning_budget_ms,
        distribution.p95_ms,
    );
    let summary = ColdStartSummary {
        benchmark: "bench_emacs_cold_start".into(),
        editor: "emacs".into(),
        config,
        environment: environment_metadata(),
        idle_cpu,
        distribution,
        budget,
        samples,
    };
    write_summary(&paths.summary_json, &summary)?;
    harness.shutdown().await?;
    print_bench_result(
        "bench_emacs_cold_start",
        &paths.summary_json,
        &paths.samples_jsonl,
        &paths.log_file,
    );
    Ok(())
}

async fn run_emacs_sample(
    harness: &ScenarioHarness,
    sample_index: usize,
    log_path: &std::path::Path,
    timeout: Duration,
) -> Result<EditorBenchSample> {
    let emacs_dir = repo_root()?.join("ide-plugins").join("emacs");
    let trace_path = harness.evidence_dir().join(format!("emacs-cold-start-{sample_index}.trace"));
    let expression = format!(
        r#"
(progn
  (require 'json)
  (defun ah-bench-trace (message)
    (write-region
     (concat (format-time-string "%FT%TZ" (current-time) t)
             " "
             message
             "\n")
     nil
     {trace_path}
     t
     'silent))
  (let ((start-time (current-time)))
    (ah-bench-trace "require-agent-harbor-start")
    (require 'agent-harbor)
    (ah-bench-trace "require-agent-harbor-complete")
    (setq agent-harbor-daemon-poll-interval 0.1)
    (setq agent-harbor-daemon-probe-timeout 5.0)
    (setq agent-harbor-sidebar-refresh-interval 60.0)
    (ah-bench-trace "agent-harbor-open-start")
    (agent-harbor)
    (ah-bench-trace "agent-harbor-open-complete")
    (agent-harbor-sidebar-stop-refresh)
    (ah-bench-trace "initial-sidebar-stop-complete")
    ;; 15 s window gives the discovery loop enough headroom for a single
    ;; probe to time out (5 s budget) and retry before this bench cell
    ;; records its first-paint measurement under full-suite parallel load.
    (let ((deadline (+ (float-time) 15.0)))
      (while (and (not (eq agent-harbor-daemon-state 'connected))
                  (< (float-time) deadline))
        (ah-bench-trace "daemon-refresh-start")
        (agent-harbor-daemon-refresh)
        (ah-bench-trace (format "daemon-refresh-complete:%s" agent-harbor-daemon-state))
        (accept-process-output nil 0.05)
        (sleep-for 0.05)))
    (ah-bench-trace "sidebar-refresh-start")
    (agent-harbor-sidebar-refresh)
    (ah-bench-trace "sidebar-refresh-complete")
    (agent-harbor-sidebar-render)
    (ah-bench-trace "sidebar-render-complete")
    (unless noninteractive
      (redisplay t))
    (ah-bench-trace "redisplay-complete")
    (let* ((buffer (get-buffer agent-harbor-buffer-name))
           (line-count (with-current-buffer buffer (count-lines (point-min) (point-max))))
           (elapsed-ms (* 1000.0 (float-time (time-subtract (current-time) start-time))))
           (payload `((loadToFirstPaintMs . ,elapsed-ms)
                      (daemonState . ,(symbol-name agent-harbor-daemon-state))
                      (endpoint . ,agent-harbor-daemon-endpoint)
                      (lineCount . ,line-count)
                      (sseEventCount . ,agent-harbor-sidebar--sse-event-count)
                      (mode . "package-load-to-first-sidebar-paint"))))
      (agent-harbor-sidebar-stop-refresh)
      (ah-bench-trace "sidebar-stop-complete")
      (agent-harbor-daemon-stop-monitor)
      (ah-bench-trace "daemon-stop-complete")
      (princ "AH_JSON_BEGIN\n")
      (princ (json-encode payload))
      (princ "\nAH_JSON_END\n")
      (ah-bench-trace "json-written"))))
"#,
        trace_path = serde_json::to_string(&trace_path.to_string_lossy())?
    );

    let mut command = command_with_editor_env("emacs", harness)?;
    command
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(emacs_dir)
        .arg("--eval")
        .arg(expression);
    let output =
        run_logged_command(command, timeout, log_path, "emacs cold-start benchmark").await?;
    let value = extract_marked_json(&output)?;
    let elapsed = value["loadToFirstPaintMs"]
        .as_f64()
        .context("Emacs benchmark JSON missing loadToFirstPaintMs")?;
    let daemon_state = value["daemonState"]
        .as_str()
        .context("Emacs benchmark JSON missing daemonState")?;
    if daemon_state != "connected" {
        bail!("Emacs cold-start sample did not reach connected daemon state: {daemon_state}");
    }
    let line_count =
        value["lineCount"].as_u64().context("Emacs benchmark JSON missing lineCount")?;
    if line_count == 0 {
        bail!("Emacs cold-start sample rendered an empty sidebar buffer");
    }
    Ok(EditorBenchSample {
        editor: "emacs".into(),
        sample_index,
        load_to_first_paint_ms: elapsed,
        details: json!({
            "daemonState": value["daemonState"],
            "endpoint": value["endpoint"],
            "lineCount": value["lineCount"],
            "sseEventCount": value["sseEventCount"],
            "mode": value["mode"],
        }),
    })
}
