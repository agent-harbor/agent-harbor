// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The daemon-backed bench test below requires `ah daemon serve`, which is
// currently Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on
// `#[cfg(unix)]`); only that test is gated so the `support` unit tests in this
// bench binary still run on Windows.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

mod support;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use ide_e2e_harness::ScenarioHarness;
use serde::Serialize;
use serde_json::{Value, json};

use support::{
    append_jsonl, append_log_line, command_with_editor_env, distribution, environment_metadata,
    extract_marked_json, fixture_path, make_paths, measure_idle_cpu, print_bench_result, repo_root,
    run_logged_command, stress_config, stress_timeout, write_summary,
};

#[derive(Debug, Serialize)]
struct StressSummary {
    benchmark: String,
    config: support::StressConfig,
    environment: support::EnvMetadata,
    idle_cpu: support::IdleCpuSample,
    configured_full_load: bool,
    surfaces: Vec<SurfaceStressResult>,
}

#[derive(Debug, Serialize)]
struct SurfaceStressResult {
    editor: String,
    status: String,
    total_tasks: usize,
    total_events: usize,
    dropped_event_count: usize,
    frame_time: Option<support::Distribution>,
    details: Value,
}

#[cfg(unix)]
#[tokio::test]
async fn bench_stress_50_tasks() -> Result<()> {
    let config = stress_config();
    let paths = make_paths(&config.output_dir, "bench_stress_50_tasks")?;
    let mut harness = ScenarioHarness::start(fixture_path("m1_macro_empty.yaml")).await?;
    harness.health_check().await?;

    let idle_cpu = measure_idle_cpu(harness.daemon_pid(), Duration::from_secs(2)).await;
    let emacs_log = sibling_log(&paths.log_file, "emacs");
    let neovim_log = sibling_log(&paths.log_file, "neovim");

    let mut surfaces = Vec::new();
    let emacs = run_emacs_stress(&harness, &config, &emacs_log)
        .await
        .context("running Emacs stress benchmark")?;
    append_jsonl(&paths.samples_jsonl, &emacs)?;
    surfaces.push(emacs);

    let neovim = run_neovim_stress(&harness, &config, &neovim_log)
        .await
        .context("running Neovim stress benchmark")?;
    append_jsonl(&paths.samples_jsonl, &neovim)?;
    surfaces.push(neovim);

    let vscode = vscode_stress_status();
    append_jsonl(&paths.samples_jsonl, &vscode)?;
    surfaces.push(vscode);

    append_log_line(
        &paths.log_file,
        &format!(
            "emacs_log={} neovim_log={}",
            emacs_log.display(),
            neovim_log.display()
        ),
    )?;
    let configured_full_load =
        config.tasks == 50 && config.event_rate_per_second == 100 && config.duration_seconds == 300;
    let summary = StressSummary {
        benchmark: "bench_stress_50_tasks".into(),
        config,
        environment: environment_metadata(),
        idle_cpu,
        configured_full_load,
        surfaces,
    };
    write_summary(&paths.summary_json, &summary)?;
    harness.shutdown().await?;
    print_bench_result(
        "bench_stress_50_tasks",
        &paths.summary_json,
        &paths.samples_jsonl,
        &paths.log_file,
    );
    Ok(())
}

async fn run_emacs_stress(
    harness: &ScenarioHarness,
    config: &support::StressConfig,
    log_path: &Path,
) -> Result<SurfaceStressResult> {
    let emacs_dir = repo_root()?.join("ide-plugins").join("emacs");
    let expression = format!(
        r#"
(progn
  (require 'json)
  (require 'cl-lib)
  (require 'agent-harbor)
  (setq agent-harbor-daemon-state 'connected)
  (setq agent-harbor-daemon-endpoint "synthetic://stress")
  (setq agent-harbor-sidebar--tasks nil)
  (setq agent-harbor-sidebar--task-sessions (make-hash-table :test #'equal))
  (setq agent-harbor-sidebar--session-events (make-hash-table :test #'equal))
  (setq agent-harbor-sidebar--session-history-counts (make-hash-table :test #'equal))
  (setq agent-harbor-sidebar--task-diff-files (make-hash-table :test #'equal))
  (setq agent-harbor-sidebar--task-feedback (make-hash-table :test #'equal))
  (dotimes (index {tasks})
    (let* ((task-id (format "stress-task-%03d" index))
           (session-id (format "stress-session-%03d" index)))
      (push `(("id" . ,task-id)
              ("prompt" . ,(format "stress task %03d" index))
              ("status" . "running"))
            agent-harbor-sidebar--tasks)
      (puthash task-id
               (list `(("id" . ,session-id)
                       ("status" . "running")
                       ("agentharborfsBranchId" . ,(format "branch-%03d" index))))
               agent-harbor-sidebar--task-sessions)
      (puthash session-id nil agent-harbor-sidebar--session-events)
      (puthash session-id 0 agent-harbor-sidebar--session-history-counts)
      (puthash task-id nil agent-harbor-sidebar--task-diff-files)
      (puthash task-id nil agent-harbor-sidebar--task-feedback)))
  (setq agent-harbor-sidebar--tasks (nreverse agent-harbor-sidebar--tasks))
  (setq agent-harbor-sidebar--selected-task-id "stress-task-000")
  (let ((buffer (get-buffer-create agent-harbor-buffer-name)))
    (with-current-buffer buffer
      (agent-harbor-sidebar-mode)
      (agent-harbor--install-header-line)))
  (let* ((total-events {total_events})
         (events-per-frame {events_per_frame})
         (frames (ceiling (/ (float total-events) events-per-frame)))
         (frame-times nil)
         (inserted-events 0)
         (dropped-events 0))
    (dotimes (_frame frames)
      (let ((frame-start (current-time)))
        (dotimes (_event events-per-frame)
          (if (>= inserted-events total-events)
              (setq dropped-events (1+ dropped-events))
            (let* ((task-index (% inserted-events {tasks}))
                   (session-id (format "stress-session-%03d" task-index))
                   (event `(("type" . "thought")
                            ("timestamp" . ,inserted-events)
                            ("thought" . ,(format "stress event %d" inserted-events)))))
              (puthash session-id
                       (cons event (gethash session-id agent-harbor-sidebar--session-events))
                       agent-harbor-sidebar--session-events)
              (puthash session-id
                       (1+ (or (gethash session-id agent-harbor-sidebar--session-history-counts) 0))
                       agent-harbor-sidebar--session-history-counts)
              (setq inserted-events (1+ inserted-events)))))
        (agent-harbor-sidebar-render)
        (redisplay t)
        (push (* 1000.0 (float-time (time-subtract (current-time) frame-start))) frame-times)))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode `((editor . "emacs")
                          (status . "measured")
                          (totalTasks . {tasks})
                          (totalEvents . ,inserted-events)
                          (droppedEventCount . ,dropped-events)
                          (frameTimesMs . ,(vconcat (nreverse frame-times)))
                          (frames . ,(length frame-times))
                          (eventsPerFrame . ,events-per-frame)))))
    (princ "\nAH_JSON_END\n")))
"#,
        tasks = config.tasks,
        total_events = total_events(config),
        events_per_frame = events_per_frame(config),
    );

    let mut command = command_with_editor_env("emacs", harness)?;
    command
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(emacs_dir)
        .arg("--eval")
        .arg(expression);
    let output = run_logged_command(
        command,
        stress_timeout(config),
        log_path,
        "emacs stress benchmark",
    )
    .await?;
    parse_stress_payload("emacs", &output, config)
}

async fn run_neovim_stress(
    harness: &ScenarioHarness,
    config: &support::StressConfig,
    log_path: &Path,
) -> Result<SurfaceStressResult> {
    let plugin_dir = repo_root()?.join("ide-plugins").join("nvim");
    let script = harness.evidence_dir().join("neovim-stress.lua");
    let lua_source = format!(
        r#"
vim.opt.runtimepath:prepend({plugin_dir:?})
local uv = vim.uv or vim.loop
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 60000,
    probe_timeout_ms = 5000,
    auto_start = false,
  }},
}})
local daemon = require("agent-harbor.daemon")
local panel = require("agent-harbor.panel")
daemon.state = "connected"
daemon.endpoint = "synthetic://stress"
panel.open()
local state = panel.state
state.tasks = {{}}
state.task_sessions = {{}}
state.session_events = {{}}
state.session_history_counts = {{}}
state.task_diff_files = {{}}
state.task_diff_status = {{}}
state.task_feedback = {{}}
state.full_sessions = {{}}
for index = 1, {tasks} do
  local task_id = ("stress-task-%03d"):format(index - 1)
  local session_id = ("stress-session-%03d"):format(index - 1)
  table.insert(state.tasks, {{
    id = task_id,
    prompt = ("stress task %03d"):format(index - 1),
    status = "running",
  }})
  state.task_sessions[task_id] = {{
    {{
      id = session_id,
      status = "running",
      agentharborfsBranchId = ("branch-%03d"):format(index - 1),
    }},
  }}
  state.session_events[session_id] = {{}}
  state.session_history_counts[session_id] = 0
  state.task_diff_files[task_id] = {{}}
  state.task_diff_status[task_id] = {{ ok = true, error = nil }}
  state.task_feedback[task_id] = {{}}
end
state.selected_task_id = "stress-task-000"
local total_events = {total_events}
local events_per_frame = {events_per_frame}
local frames = math.ceil(total_events / events_per_frame)
local frame_times = {{}}
local inserted_events = 0
local dropped_events = 0
for _frame = 1, frames do
  local frame_start = uv.hrtime()
  for _event = 1, events_per_frame do
    if inserted_events >= total_events then
      dropped_events = dropped_events + 1
    else
      local task_index = inserted_events % {tasks}
      local session_id = ("stress-session-%03d"):format(task_index)
      table.insert(state.session_events[session_id], {{
        type = "thought",
        timestamp = inserted_events,
        thought = ("stress event %d"):format(inserted_events),
      }})
      state.session_history_counts[session_id] = (state.session_history_counts[session_id] or 0) + 1
      inserted_events = inserted_events + 1
    end
  end
  panel.render()
  vim.cmd("redraw")
  table.insert(frame_times, (uv.hrtime() - frame_start) / 1000000.0)
end
local payload = {{
  editor = "neovim",
  status = "measured",
  totalTasks = {tasks},
  totalEvents = inserted_events,
  droppedEventCount = dropped_events,
  frameTimesMs = frame_times,
  frames = #frame_times,
  eventsPerFrame = events_per_frame,
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
        plugin_dir = plugin_dir.to_string_lossy(),
        tasks = config.tasks,
        total_events = total_events(config),
        events_per_frame = events_per_frame(config),
    );
    std::fs::write(&script, lua_source)
        .with_context(|| format!("writing Neovim stress script {}", script.display()))?;

    let mut command = command_with_editor_env("nvim", harness)?;
    command
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script);
    let output = run_logged_command(
        command,
        stress_timeout(config),
        log_path,
        "neovim stress benchmark",
    )
    .await?;
    parse_stress_payload("neovim", &output, config)
}

fn parse_stress_payload(
    editor: &str,
    output: &str,
    config: &support::StressConfig,
) -> Result<SurfaceStressResult> {
    let value = extract_marked_json(output)?;
    let frame_times = value["frameTimesMs"]
        .as_array()
        .context("stress payload missing frameTimesMs")?
        .iter()
        .map(|item| item.as_f64().context("frame time was not numeric"))
        .collect::<Result<Vec<_>>>()?;
    let measured_tasks = value["totalTasks"].as_u64().unwrap_or_default() as usize;
    let measured_events = value["totalEvents"].as_u64().unwrap_or_default() as usize;
    let expected_events = total_events(config);
    if measured_tasks != config.tasks {
        anyhow::bail!(
            "{editor} stress payload reported {measured_tasks} tasks, expected {}",
            config.tasks
        );
    }
    if measured_events != expected_events {
        anyhow::bail!(
            "{editor} stress payload reported {measured_events} events, expected {expected_events}"
        );
    }
    if frame_times.is_empty() {
        anyhow::bail!("{editor} stress payload did not include frame-time samples");
    }
    Ok(SurfaceStressResult {
        editor: editor.into(),
        status: value["status"].as_str().unwrap_or("measured").into(),
        total_tasks: measured_tasks,
        total_events: measured_events,
        dropped_event_count: value["droppedEventCount"].as_u64().unwrap_or_default() as usize,
        frame_time: Some(distribution(&frame_times)?),
        details: json!({
            "frames": frame_times.len(),
            "eventsPerFrame": value["eventsPerFrame"],
            "configuredDurationSeconds": config.duration_seconds,
            "syntheticUnpacedReplay": true,
            "limitation": "The Rust stress harness replays the configured event volume as fast as the editor can render it; duration controls event count and timeout, not wall-clock pacing.",
        }),
    })
}

fn vscode_stress_status() -> SurfaceStressResult {
    let repo = repo_root().ok();
    let bench_file_exists = repo.as_ref().is_some_and(|root| {
        root.join("ide-plugins/vscode/test/wdio/bench/cold-start.bench.ts").exists()
    });
    let yarn_available = which::which("yarn").is_ok();
    SurfaceStressResult {
        editor: "vscode".into(),
        status: "degraded-not-run-by-rust-harness".into(),
        total_tasks: 0,
        total_events: 0,
        dropped_event_count: 0,
        frame_time: None,
        details: json!({
            "benchFilePresent": bench_file_exists,
            "yarnAvailable": yarn_available,
            "note": "VS Code stress runtime is WDIO/Electron dependent and is reported as degraded from the Rust stress harness until the WDIO stress surface is enabled; cold-start WDIO preflight remains warning-only.",
        }),
    }
}

fn total_events(config: &support::StressConfig) -> usize {
    config.event_rate_per_second.saturating_mul(config.duration_seconds as usize)
}

fn events_per_frame(config: &support::StressConfig) -> usize {
    let frames_per_second = config.target_frame_rate.min(config.event_rate_per_second).max(1);
    config.event_rate_per_second.saturating_add(frames_per_second - 1) / frames_per_second
}

fn sibling_log(base: &Path, editor: &str) -> std::path::PathBuf {
    let stem = base.file_stem().and_then(|name| name.to_str()).unwrap_or("bench-stress");
    base.with_file_name(format!("{stem}.{editor}.log"))
}
