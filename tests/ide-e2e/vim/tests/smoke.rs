// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::Value;
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";

#[tokio::test]
async fn scenario_neovim_daemon_smoke() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;

    let value = run_neovim_json(
        &harness,
        r#"
local ah = require("agent-harbor")
ah.setup({
  daemon = {
    poll_interval_ms = 100,
    probe_timeout_ms = 5000,
    auto_start = false,
  },
})

local daemon = require("agent-harbor.daemon")
for _ = 1, 100 do
  if daemon.refresh() == "connected" then
    break
  end
  vim.wait(50)
end

local payload = {
  state = daemon.state,
  endpoint = daemon.endpoint,
  health = daemon.last_health,
  capabilities = daemon.last_capabilities,
  error = daemon.last_error,
  statusline = ah.statusline(),
  nativeStatusline = ah.native_statusline(),
  lualine = ah.lualine_component(),
  taskFields = require("agent-harbor.models").schemas.TaskResponse,
}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    assert_eq!(value["state"], "connected", "Neovim daemon state: {value}");
    assert_eq!(
        value["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Neovim should discover the harness daemon through the PID file"
    );
    assert_eq!(value["health"]["status"], "ok", "health probe: {value}");
    assert!(
        value["capabilities"]["mode"].is_string(),
        "capabilities probe should come from the real daemon: {value}"
    );
    assert_eq!(
        value["statusline"].as_str(),
        Some("AH ● connected"),
        "statusline should report connected: {value}"
    );
    assert_eq!(
        value["lualine"].as_str(),
        Some("AH ● connected"),
        "lualine component should report connected: {value}"
    );
    assert!(
        value["nativeStatusline"]
            .as_str()
            .is_some_and(|line| line.contains("AgentHarborConnected")),
        "native statusline should use the connected highlight group: {value}"
    );
    assert!(
        value["taskFields"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|field| field == "session_count")),
        "Lua models should expose the mirrored M0 task schema: {value}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn neovim_diff_parser_accepts_camel_case_untracked_files() -> Result<()> {
    let value = run_standalone_neovim_json(
        "neovim-diff-parser",
        r#"
local panel = require("agent-harbor.panel")
local payload = {
  camel = panel._test_diff_files_from_response({
    untrackedFiles = { ".ah/feedback/immediate-response.txt" },
    stat = " .status.org | 2 ++\n"
  }),
  snake = panel._test_diff_files_from_response({
    untracked_files = { "src/lib.rs" },
    stat = " README.md | 1 +\n"
  }),
}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    assert!(
        value["camel"].as_array().is_some_and(|files| files
            .iter()
            .any(|file| file == ".ah/feedback/immediate-response.txt")),
        "camelCase untrackedFiles should be retained: {value}"
    );
    assert!(
        value["camel"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == ".status.org")),
        "stat files should still be retained: {value}"
    );
    assert!(
        value["snake"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == "src/lib.rs")),
        "snake_case untracked_files should remain supported: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn neovim_selected_session_prefers_agent_stream_over_startup_anchor() -> Result<()> {
    let value = run_standalone_neovim_json(
        "neovim-selected-session-skips-startup-anchor",
        r#"
local panel = require("agent-harbor.panel")
local state = panel.state
state.tasks = {
  { id = "task-1", status = "completed", prompt = "Startup anchor" },
}
state.tasks_loaded = true
state.selected_task_id = "task-1"
state.selected_stream_session_id = nil
state.task_sessions = {
  ["task-1"] = {
    { id = "coordinator", role = "coordinator", status = "completed" },
    { id = "supervisor", role = "supervisor", status = "completed" },
    { id = "reviewer", role = "reviewer", status = "completed" },
    { id = "startup", role = "startup", status = "running" },
    { id = "implementation", role = "implementation", status = "completed" },
  },
}
state.session_events = {
  startup = {
    { type = "status", status = "running", timestamp = 1 },
  },
  coordinator = {
    { type = "status", status = "completed", timestamp = 2 },
    { type = "log", message = "coordinator finished", timestamp = 3 },
  },
  implementation = {
    { type = "status", status = "completed", timestamp = 4 },
    { type = "log", message = "implementation finished", timestamp = 5 },
  },
}
state.session_history_counts = {
  startup = 1,
  coordinator = 2,
  supervisor = 1,
  reviewer = 1,
  implementation = 2,
}
state.history_loaded = {
  startup = true,
  coordinator = true,
  supervisor = true,
  reviewer = true,
  implementation = true,
}
local payload = panel.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    assert_eq!(
        value["selectedSessionId"].as_str(),
        Some("implementation"),
        "automatic stream selection should skip startup anchors once an agent stream exists: {value}"
    );
    assert_eq!(
        value["timelineEventCount"].as_u64(),
        Some(2),
        "timeline count should come from the selected agent stream: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn neovim_selected_session_uses_event_status_for_active_streams() -> Result<()> {
    let value = run_standalone_neovim_json(
        "neovim-selected-session-event-status",
        r#"
local panel = require("agent-harbor.panel")
local state = panel.state
state.tasks = {
  { id = "task-1", status = "running", prompt = "Immediate feedback approval" },
}
state.tasks_loaded = true
state.selected_task_id = "task-1"
state.selected_stream_session_id = nil
state.task_sessions = {
  ["task-1"] = {
    { id = "coordinator", role = "coordinator", status = "running" },
    { id = "supervisor", role = "supervisor", status = "paused" },
    { id = "startup", role = "startup", status = "running" },
  },
}
state.session_events = {
  coordinator = {
    { type = "status", status = "running", timestamp = 1 },
    { type = "status", status = "completed", timestamp = 2 },
    { type = "log", message = "coordinator finished", timestamp = 3 },
  },
  supervisor = {
    { type = "status", status = "running", timestamp = 4 },
    { type = "log", message = "feedback-immediate-001", timestamp = 5 },
    { type = "status", status = "paused", timestamp = 6 },
  },
  startup = {
    { type = "status", status = "running", timestamp = 7 },
  },
}
state.session_history_counts = {
  coordinator = 3,
  supervisor = 3,
  startup = 1,
}
state.history_loaded = {
  coordinator = true,
  supervisor = true,
  startup = true,
}
local payload = panel.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    assert_eq!(
        value["selectedSessionId"].as_str(),
        Some("supervisor"),
        "automatic stream selection should not treat stale running summaries as active once terminal events arrive: {value}"
    );
    assert_eq!(
        value["timelineEventCount"].as_u64(),
        Some(3),
        "timeline count should come from the active supervisor stream: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn neovim_timeline_unwraps_nested_sub_agent_events() -> Result<()> {
    let value = run_standalone_neovim_json(
        "neovim-timeline-nested-sub-agent",
        r#"
local timeline = require("agent-harbor.timeline")
local function bytes(text)
  local out = {}
  for index = 1, #text do
    table.insert(out, string.byte(text, index))
  end
  return out
end
local inner = {
  type = "log",
  timestamp = 3,
  message = "Checkpoint phase 3 complete",
}
local middle = {
  type = "sub_agent",
  timestamp = 2,
  innerEvent = bytes(vim.json.encode(inner)),
}
local outer = {
  type = "sub_agent",
  timestamp = 1,
  innerEvent = bytes(vim.json.encode(middle)),
}
local object_outer = {
  type = "sub_agent",
  timestamp = 4,
  innerEvent = {
    type = "sub_agent",
    timestamp = 5,
    innerEvent = inner,
  },
}
local cards = timeline.cards({
  { sessionId = "supervisor", events = { outer, object_outer } },
})
print("AH_JSON_BEGIN")
print(vim.json.encode({ cards = cards }))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    let cards = value["cards"].as_array().context("cards should be an array")?;
    let visible_text = cards
        .iter()
        .filter_map(|card| card["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        cards.len(),
        2,
        "fixture should render both nested payload shapes: {value}"
    );
    for card in cards {
        assert_eq!(
            card["eventType"].as_str(),
            Some("log"),
            "nested sub-agent card should expose the innermost event type: {value}"
        );
    }
    assert_eq!(
        visible_text.matches("Checkpoint phase 3 complete").count(),
        2,
        "nested sub-agent cards should render the innermost event text: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn neovim_uri_task_link_selects_branch_session_stream() -> Result<()> {
    let value = run_standalone_neovim_json(
        "neovim-uri-task-link-selects-branch-session",
        r#"
local ah = require("agent-harbor")
ah.setup({
  daemon = { auto_start = false },
  panel = { refresh_interval_ms = 1000 },
})
local daemon = require("agent-harbor.daemon")
local rest = require("agent-harbor.rest")
local panel = require("agent-harbor.panel")
local workspace = require("agent-harbor.workspace")

daemon.state = "connected"
daemon.endpoint = "http://127.0.0.1:1"
panel.state.tasks = {
  { id = "task-1", status = "running", prompt = "URI task" },
}
panel.state.tasks_loaded = true
panel.state.task_sessions = {}
panel.state.selected_task_id = nil
panel.state.selected_stream_session_id = nil
panel.refresh = function() end
panel.render = function() end

local sessions = {
  { id = "implementation", status = "running" },
  { id = "reviewer", status = "completed", agentharborfsBranchId = "branch-reviewer" },
}
local branches = {
  { id = "branch-reviewer", sessionId = "reviewer", workspacePath = "/tmp/branch-reviewer" },
}
local focused = nil
rest.task_sessions = function(_endpoint, _task_id, _opts)
  return sessions
end
rest.list_branches = function(_endpoint, _opts)
  return branches
end
workspace.focus = function(task_id, opts)
  focused = { taskId = task_id, branchId = opts and opts.branch_id or nil }
  return focused
end

local result = require("agent-harbor.uri").open("agent-harbor://task/task-1")
local state = panel.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode({
  result = result,
  selectedTaskId = state.selectedTaskId,
  selectedSessionId = state.selectedSessionId,
  selectedStreamOverride = panel.state.selected_stream_session_id,
  focused = focused,
}))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    assert_eq!(
        value["selectedTaskId"].as_str(),
        Some("task-1"),
        "URI task route should focus the linked task: {value}"
    );
    assert_eq!(
        value["selectedStreamOverride"].as_str(),
        Some("reviewer"),
        "URI task route should set the panel stream override: {value}"
    );
    assert_eq!(
        value["selectedSessionId"].as_str(),
        Some("reviewer"),
        "URI task route should keep the branch-owning session selected: {value}"
    );
    assert_eq!(
        value["result"]["sessionId"].as_str(),
        Some("reviewer"),
        "URI result should report the branch-owning session: {value}"
    );
    assert_eq!(
        value["focused"]["branchId"].as_str(),
        Some("branch-reviewer"),
        "URI task route should focus the branch associated with the selected session: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn neovim_task_status_prefers_terminal_task_over_running_child_session() -> Result<()> {
    let value = run_standalone_neovim_json(
        "neovim-task-status-terminal-task",
        r#"
local panel = require("agent-harbor.panel")
local state = panel.state
state.tasks = {
  { id = "task-1", status = "completed", prompt = "Two milestones with fleet" },
}
state.tasks_loaded = true
state.selected_task_id = "task-1"
state.task_sessions = {
  ["task-1"] = {
    { id = "manager", status = "completed" },
    { id = "implementation", status = "running" },
  },
}
state.session_events = {
  manager = {
    { type = "status", status = "completed", timestamp = 1 },
  },
  implementation = {
    { type = "status", status = "running", timestamp = 2 },
  },
}
state.session_history_counts = {
  manager = 1,
  implementation = 1,
}
local payload = panel.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .await?;

    assert_eq!(
        value["focusedStatus"], "completed",
        "completed task status should outrank a later running child session: {value}"
    );
    assert_eq!(
        value["tasks"][0]["status"], "completed",
        "task row status should match the focused status: {value}"
    );
    Ok(())
}

async fn run_neovim_json(harness: &ScenarioHarness, lua_source: &str) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let script = harness.evidence_dir().join("neovim-smoke.lua");
    let log = harness.evidence_dir().join("neovim-smoke.log");
    let stdout_path = harness.evidence_dir().join("neovim-smoke.stdout");
    let stderr_path = harness.evidence_dir().join("neovim-smoke.stderr");
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )
    .with_context(|| format!("writing Neovim smoke script {}", script.display()))?;

    let mut command = Command::new("nvim");
    command
        .kill_on_drop(true)
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL");

    let stdout_file = std::fs::File::create(&stdout_path)
        .with_context(|| format!("creating {}", stdout_path.display()))?;
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("creating {}", stderr_path.display()))?;
    let mut child = command
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .context("spawning Neovim headless harness")?;
    let status = match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
        Ok(result) => result.context("running Neovim headless harness")?,
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            write_neovim_log(&log, &script, "timed out after 60s", &stdout, &stderr)?;
            return Err(error).context(format!(
                "Neovim headless harness timed out after 60s; log: {} ({} bytes)",
                log.display(),
                std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
            ));
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    std::fs::write(
        &log,
        format!(
            "status: {}\nscript: {}\nstdout:\n{}\nstderr:\n{}",
            status,
            script.display(),
            stdout,
            stderr
        ),
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))?;

    if !status.success() {
        bail!(
            "Neovim exited with status {}; log: {} ({} bytes)",
            status,
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}")).with_context(|| {
        format!(
            "extracting marked JSON from Neovim output; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    })
}

async fn run_standalone_neovim_json(script_stem: &str, lua_source: &str) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_root = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_root)
        .with_context(|| format!("creating {}", tmp_root.display()))?;
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let run_dir = tmp_root.join(format!("{script_stem}-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&run_dir).with_context(|| format!("creating {}", run_dir.display()))?;

    let script = run_dir.join(format!("{script_stem}.lua"));
    let log = run_dir.join(format!("{script_stem}.log"));
    let stdout_path = run_dir.join(format!("{script_stem}.stdout"));
    let stderr_path = run_dir.join(format!("{script_stem}.stderr"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )
    .with_context(|| format!("writing Neovim script {}", script.display()))?;

    let stdout_file = std::fs::File::create(&stdout_path)
        .with_context(|| format!("creating {}", stdout_path.display()))?;
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("creating {}", stderr_path.display()))?;
    let mut child = Command::new("nvim")
        .kill_on_drop(true)
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("TMPDIR", &run_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .context("spawning standalone Neovim harness")?;

    let status = match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
        Ok(result) => result.context("running standalone Neovim harness")?,
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            write_neovim_log(&log, &script, "timed out after 30s", &stdout, &stderr)?;
            return Err(error).context(format!(
                "standalone Neovim harness timed out after 30s; log: {} ({} bytes)",
                log.display(),
                std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
            ));
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    write_neovim_log(&log, &script, &status.to_string(), &stdout, &stderr)?;
    if !status.success() {
        bail!(
            "standalone Neovim exited with status {}; log: {} ({} bytes)",
            status,
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}")).with_context(|| {
        format!(
            "extracting marked JSON from standalone Neovim output; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    })
}

fn write_neovim_log(
    log: &Path,
    script: &Path,
    status: &str,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    std::fs::write(
        log,
        format!(
            "status: {status}\nscript: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            script.display()
        ),
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}
