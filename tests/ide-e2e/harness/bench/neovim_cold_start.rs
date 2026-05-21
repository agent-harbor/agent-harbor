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
async fn bench_neovim_cold_start() -> Result<()> {
    let config = cold_start_config("neovim");
    let paths = make_paths(&config.output_dir, "bench_neovim_cold_start")?;
    let mut harness = ScenarioHarness::start(fixture_path("m1_macro_empty.yaml")).await?;
    harness.health_check().await?;

    let idle_cpu = measure_idle_cpu(harness.daemon_pid(), Duration::from_secs(2)).await;
    let mut samples = Vec::with_capacity(config.samples);
    for index in 0..config.samples {
        let sample = run_neovim_sample(&harness, index, &paths.log_file, sample_timeout(&config))
            .await
            .with_context(|| format!("running Neovim cold-start sample {index}"))?;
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
        benchmark: "bench_neovim_cold_start".into(),
        editor: "neovim".into(),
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
        "bench_neovim_cold_start",
        &paths.summary_json,
        &paths.samples_jsonl,
        &paths.log_file,
    );
    Ok(())
}

async fn run_neovim_sample(
    harness: &ScenarioHarness,
    sample_index: usize,
    log_path: &std::path::Path,
    timeout: Duration,
) -> Result<EditorBenchSample> {
    let plugin_dir = repo_root()?.join("ide-plugins").join("nvim");
    let script = harness.evidence_dir().join(format!("neovim-cold-start-{sample_index}.lua"));
    let lua_source = format!(
        r#"
vim.opt.runtimepath:prepend({plugin_dir:?})
local uv = vim.uv or vim.loop
local start = uv.hrtime()
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 100,
    probe_timeout_ms = 1000,
    auto_start = false,
  }},
}})
vim.cmd("AgentHarbor")
local daemon = require("agent-harbor.daemon")
local panel = require("agent-harbor.panel")
local deadline = uv.now() + 5000
while daemon.state ~= "connected" and uv.now() < deadline do
  daemon.refresh()
  panel.refresh()
  vim.wait(50, function()
    return daemon.state == "connected"
  end, 10)
end
panel.refresh()
panel.render()
vim.cmd("redraw")
local elapsed_ms = (uv.hrtime() - start) / 1000000.0
local payload = {{
  loadToFirstPaintMs = elapsed_ms,
  daemonState = daemon.state,
  endpoint = daemon.endpoint,
  lineCount = vim.api.nvim_buf_line_count(require("agent-harbor.panel").state.bufnr),
  sseEventCount = require("agent-harbor.panel").state.sse_event_count,
  mode = "module-load-to-first-sidebar-paint",
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
vim.cmd("quitall!")
"#,
        plugin_dir = plugin_dir.to_string_lossy()
    );
    std::fs::write(&script, lua_source)
        .with_context(|| format!("writing Neovim benchmark script {}", script.display()))?;

    let mut command = command_with_editor_env("nvim", harness)?;
    command
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script);
    let output =
        run_logged_command(command, timeout, log_path, "neovim cold-start benchmark").await?;
    let value = extract_marked_json(&output)?;
    let elapsed = value["loadToFirstPaintMs"]
        .as_f64()
        .context("Neovim benchmark JSON missing loadToFirstPaintMs")?;
    let daemon_state = value["daemonState"]
        .as_str()
        .context("Neovim benchmark JSON missing daemonState")?;
    if daemon_state != "connected" {
        bail!("Neovim cold-start sample did not reach connected daemon state: {daemon_state}");
    }
    let line_count =
        value["lineCount"].as_u64().context("Neovim benchmark JSON missing lineCount")?;
    if line_count == 0 {
        bail!("Neovim cold-start sample rendered an empty sidebar buffer");
    }
    Ok(EditorBenchSample {
        editor: "neovim".into(),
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
