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
async fn scenario_emacs_daemon_smoke() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;

    let value = run_emacs_json(
        &harness,
        r#"
(progn
  (require 'json)
  (require 'agent-harbor)
  (setq agent-harbor-daemon-poll-interval 0.1)
  (setq agent-harbor-daemon-probe-timeout 5.0)
  (agent-harbor)
  ;; 15 s window gives the discovery loop enough headroom for a single
  ;; probe to time out (5 s budget) and retry before this smoke test
  ;; declares the daemon disconnected under full-suite parallel load.
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (not (eq agent-harbor-daemon-state 'connected))
                (< (float-time) deadline))
      (accept-process-output nil 0.05)
      (sleep-for 0.05)))
  (let* ((buffer (get-buffer agent-harbor-buffer-name))
         (header (substring-no-properties
                  (with-current-buffer buffer (agent-harbor-header-line))))
         (header-installed (with-current-buffer buffer (not (null header-line-format))))
         (payload `((state . ,(symbol-name agent-harbor-daemon-state))
                    (header . ,header)
                    (headerInstalled . ,header-installed)
                    (endpoint . ,agent-harbor-daemon-endpoint)
                    (health . ,agent-harbor-daemon-last-health)
                    (capabilities . ,agent-harbor-daemon-last-capabilities)
                    (error . ,agent-harbor-daemon-last-error))))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode payload))
    (princ "\nAH_JSON_END\n")))
"#,
    )
    .await?;

    assert_eq!(value["state"], "connected", "Emacs daemon state: {value}");
    assert_eq!(value["header"], "AH ● connected", "header line: {value}");
    assert_eq!(
        value["headerInstalled"], true,
        "Agent Harbor buffer should install header-line-format"
    );
    assert_eq!(
        value["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Emacs should discover the harness daemon through the PID file"
    );
    assert_eq!(value["health"]["status"], "ok", "health probe: {value}");
    assert!(
        value["capabilities"]["mode"].is_string(),
        "capabilities probe should come from the real daemon: {value}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_emacs_rest_client_round_trip() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;

    let daemon_tasks = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building direct daemon HTTP client")?
        .get(format!("{}/api/v1/tasks", harness.daemon_base_url()))
        .send()
        .await
        .context("requesting daemon task list directly")?
        .error_for_status()
        .context("daemon task list returned non-success status")?
        .json::<Value>()
        .await
        .context("parsing direct daemon task list")?;
    let expected_ids = task_ids(&daemon_tasks)?;

    let value = run_emacs_json(
        &harness,
        r#"
(progn
  (require 'json)
  (require 'agent-harbor-daemon)
  (require 'agent-harbor-rest)
  (agent-harbor-daemon-refresh)
  (let* ((tasks (agent-harbor-rest-list-tasks))
         (ids (mapcar #'agent-harbor-task-id tasks))
         (statuses (mapcar #'agent-harbor-task-status tasks)))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode `((state . ,(symbol-name agent-harbor-daemon-state))
                          (endpoint . ,agent-harbor-daemon-endpoint)
                          (ids . ,(vconcat ids))
                          (statuses . ,(vconcat statuses))
                          (count . ,(length tasks)))))
    (princ "\nAH_JSON_END\n")))
"#,
    )
    .await?;

    assert_eq!(
        value["state"], "connected",
        "Emacs discovery failed: {value}"
    );
    assert_eq!(
        value["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Emacs REST client should use the discovered daemon"
    );
    assert_eq!(
        strings_from_array(&value["ids"])?,
        expected_ids,
        "Emacs task list should match the daemon task list"
    );
    assert_eq!(
        value["count"].as_u64(),
        Some(expected_ids.len() as u64),
        "Emacs should return one model per daemon task"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn emacs_modified_files_include_all_selected_task_sessions() -> Result<()> {
    let value = run_standalone_emacs_json(
        "emacs-modified-files-all-sessions",
        r#"
(progn
  (require 'json)
  (require 'agent-harbor-sidebar)
  (setq agent-harbor-sidebar--tasks
        '(((id . "task-1") (status . "completed") (prompt . "Presence route switch"))))
  (setq agent-harbor-sidebar--selected-task-id "task-1")
  (setq agent-harbor-sidebar--selected-stream-session-id "supervisor")
  (setq agent-harbor-sidebar--task-sessions (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--session-events (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--task-diff-files (make-hash-table :test 'equal))
  (puthash "task-1"
           '(((id . "manager") (status . "completed"))
             ((id . "implementation") (status . "completed"))
             ((id . "supervisor") (status . "completed")))
           agent-harbor-sidebar--task-sessions)
  (puthash "implementation"
           '(((type . "file_edit")
              (timestamp . 1)
              (file_path . ".ah/notifications/route.txt")))
           agent-harbor-sidebar--session-events)
  (puthash "supervisor"
           '(((type . "file_edit")
              (timestamp . 2)
              (file_path . ".status.org")))
           agent-harbor-sidebar--session-events)
  (puthash "manager"
           '(((type . "diff")
              (timestamp . 3)
              (path . "review/notes.txt")))
           agent-harbor-sidebar--session-events)
  (let ((payload `((selectedSessionId . ,(agent-harbor-sidebar--selected-session-id))
                   (modifiedFiles . ,(vconcat (agent-harbor-sidebar--modified-files))))))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode payload))
    (princ "\nAH_JSON_END\n")))
"#,
    )
    .await?;

    assert_eq!(
        value["selectedSessionId"].as_str(),
        Some("supervisor"),
        "test fixture should keep supervisor as the selected stream: {value}"
    );
    assert!(
        value["modifiedFiles"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == ".ah/notifications/route.txt")),
        "modified files should include implementation-session edits: {value}"
    );
    assert!(
        value["modifiedFiles"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == ".status.org")),
        "modified files should still include selected-stream edits: {value}"
    );
    assert!(
        value["modifiedFiles"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == "review/notes.txt")),
        "modified files should include diff event paths: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn emacs_selected_session_prefers_agent_stream_over_startup_anchor() -> Result<()> {
    let value = run_standalone_emacs_json(
        "emacs-selected-session-skips-startup-anchor",
        r#"
(progn
  (require 'json)
  (require 'agent-harbor-sidebar)
  (setq agent-harbor-sidebar--tasks
        '(((id . "task-1") (status . "completed") (prompt . "Startup anchor"))))
  (setq agent-harbor-sidebar--selected-task-id "task-1")
  (setq agent-harbor-sidebar--selected-stream-session-id nil)
  (setq agent-harbor-sidebar--task-sessions (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--session-events (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--session-history-counts (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--history-loaded (make-hash-table :test 'equal))
  (puthash "task-1"
           '(((id . "coordinator") (role . "coordinator") (status . "completed"))
             ((id . "supervisor") (role . "supervisor") (status . "completed"))
             ((id . "reviewer") (role . "reviewer") (status . "completed"))
             ((id . "startup") (role . "startup") (status . "running"))
             ((id . "implementation") (role . "implementation") (status . "completed")))
           agent-harbor-sidebar--task-sessions)
  (puthash "startup"
           '(((type . "status")
              (status . "running")
              (timestamp . 1)))
           agent-harbor-sidebar--session-events)
  (puthash "coordinator"
           '(((type . "status")
              (status . "completed")
              (timestamp . 2))
             ((type . "log")
              (message . "coordinator finished")
              (timestamp . 3)))
           agent-harbor-sidebar--session-events)
  (puthash "implementation"
           '(((type . "status")
              (status . "completed")
              (timestamp . 4))
             ((type . "log")
              (message . "implementation finished")
              (timestamp . 5)))
           agent-harbor-sidebar--session-events)
  (puthash "startup" 1 agent-harbor-sidebar--session-history-counts)
  (puthash "coordinator" 2 agent-harbor-sidebar--session-history-counts)
  (puthash "supervisor" 1 agent-harbor-sidebar--session-history-counts)
  (puthash "reviewer" 1 agent-harbor-sidebar--session-history-counts)
  (puthash "implementation" 2 agent-harbor-sidebar--session-history-counts)
  (puthash "startup" t agent-harbor-sidebar--history-loaded)
  (puthash "coordinator" t agent-harbor-sidebar--history-loaded)
  (puthash "supervisor" t agent-harbor-sidebar--history-loaded)
  (puthash "reviewer" t agent-harbor-sidebar--history-loaded)
  (puthash "implementation" t agent-harbor-sidebar--history-loaded)
  (let ((payload (agent-harbor-test-side-panel-state)))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode payload))
    (princ "\nAH_JSON_END\n")))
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
async fn emacs_timeline_unwraps_nested_sub_agent_events() -> Result<()> {
    let value = run_standalone_emacs_json(
        "emacs-timeline-nested-sub-agent",
        r#"
(progn
  (require 'json)
  (require 'agent-harbor-sidebar)
  (let* ((inner '((type . "log")
                  (timestamp . 3)
                  (message . "Checkpoint phase 3 complete")))
         (middle `((type . "sub_agent")
                   (timestamp . 2)
                   (innerEvent . ,(string-to-list (json-encode inner)))))
         (outer `((type . "sub_agent")
                  (timestamp . 1)
                  (innerEvent . ,(string-to-list (json-encode middle)))))
         (object-outer `((type . "sub_agent")
                         (timestamp . 4)
                         (innerEvent . ((type . "sub_agent")
                                        (timestamp . 5)
                                        (innerEvent . ,inner))))))
    (setq agent-harbor-sidebar--tasks
          '(((id . "task-1") (status . "completed") (prompt . "Long running checkpoints"))))
    (setq agent-harbor-sidebar--selected-task-id "task-1")
    (setq agent-harbor-sidebar--selected-stream-session-id "supervisor")
    (setq agent-harbor-sidebar--task-sessions (make-hash-table :test 'equal))
    (setq agent-harbor-sidebar--session-events (make-hash-table :test 'equal))
    (setq agent-harbor-sidebar--session-history-counts (make-hash-table :test 'equal))
    (setq agent-harbor-sidebar--history-loaded (make-hash-table :test 'equal))
    (puthash "task-1"
             '(((id . "supervisor") (role . "supervisor") (status . "completed")))
             agent-harbor-sidebar--task-sessions)
    (puthash "supervisor" (list outer object-outer) agent-harbor-sidebar--session-events)
    (puthash "supervisor" 2 agent-harbor-sidebar--session-history-counts)
    (puthash "supervisor" t agent-harbor-sidebar--history-loaded)
    (let ((payload (agent-harbor-test-side-panel-state)))
      (princ "AH_JSON_BEGIN\n")
      (princ (json-encode payload))
      (princ "\nAH_JSON_END\n"))))
"#,
    )
    .await?;

    assert_eq!(
        value["selectedSessionId"].as_str(),
        Some("supervisor"),
        "fixture should keep the nested supervisor stream selected: {value}"
    );
    let cards = value["timelineCards"].as_array().context("timelineCards should be an array")?;
    assert_eq!(
        cards.len(),
        2,
        "fixture should render both nested payload shapes: {value}"
    );
    let visible_text = cards
        .iter()
        .filter_map(|card| card["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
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
async fn emacs_uri_task_link_selects_branch_session_stream() -> Result<()> {
    let value = run_standalone_emacs_json(
        "emacs-uri-task-link-selects-branch-session",
        r#"
(progn
  (require 'cl-lib)
  (require 'json)
  (require 'agent-harbor-uri)
  (setq agent-harbor-sidebar--tasks
        '(((id . "task-1") (status . "running") (prompt . "URI task"))))
  (setq agent-harbor-sidebar--selected-task-id nil)
  (setq agent-harbor-sidebar--selected-stream-session-id nil)
  (setq agent-harbor-sidebar--task-sessions (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--session-events (make-hash-table :test 'equal))
  (let* ((sessions '(((id . "implementation") (status . "running"))
                     ((id . "reviewer") (status . "completed")
                      (agentharborfsBranchId . "branch-reviewer"))))
         (branches '(((id . "branch-reviewer")
                      (sessionId . "reviewer")
                      (workspacePath . "/tmp/branch-reviewer"))))
         (reroot nil))
    (cl-letf (((symbol-function 'agent-harbor-uri--ensure-daemon) (lambda () t))
              ((symbol-function 'agent-harbor-rest-task-sessions)
               (lambda (_task-id) sessions))
              ((symbol-function 'agent-harbor-rest-list-branches-raw)
               (lambda (&rest _args) branches))
              ((symbol-function 'agent-harbor-sidebar-open) (lambda () nil))
              ((symbol-function 'agent-harbor-sidebar-refresh) (lambda () nil))
              ((symbol-function 'agent-harbor-sidebar-render) (lambda () nil))
              ((symbol-function 'agent-harbor-workspace-reroot)
               (lambda (&rest args) (setq reroot args))))
      (let* ((result (agent-harbor-uri--open-route
                      '((kind . task) (taskId . "task-1"))))
             (payload `((result . ,result)
                        (selectedTaskId . ,agent-harbor-sidebar--selected-task-id)
                        (selectedStreamOverride . ,agent-harbor-sidebar--selected-stream-session-id)
                        (selectedSessionId . ,(agent-harbor-sidebar--selected-session-id))
                        (reroot . ,(vconcat reroot)))))
        (princ "AH_JSON_BEGIN\n")
        (princ (json-encode payload))
        (princ "\nAH_JSON_END\n")))))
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
        "URI task route should set the sidebar stream override: {value}"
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
        value["reroot"][2].as_str(),
        Some("branch-reviewer"),
        "URI task route should reroot to the branch associated with the selected session: {value}"
    );
    Ok(())
}

#[tokio::test]
async fn emacs_task_status_prefers_terminal_task_over_running_child_session() -> Result<()> {
    let value = run_standalone_emacs_json(
        "emacs-task-status-terminal-task",
        r#"
(progn
  (require 'json)
  (require 'agent-harbor-sidebar)
  (setq agent-harbor-sidebar--tasks
        '(((id . "task-1")
           (status . "completed")
           (prompt . "Two milestones with fleet"))))
  (setq agent-harbor-sidebar--selected-task-id "task-1")
  (setq agent-harbor-sidebar--task-sessions (make-hash-table :test 'equal))
  (setq agent-harbor-sidebar--session-events (make-hash-table :test 'equal))
  (puthash "task-1"
           '(((id . "manager") (status . "completed"))
             ((id . "implementation") (status . "running")))
           agent-harbor-sidebar--task-sessions)
  (puthash "manager"
           '(((type . "status")
              (status . "completed")
              (timestamp . 1)))
           agent-harbor-sidebar--session-events)
  (puthash "implementation"
           '(((type . "status")
              (status . "running")
              (timestamp . 2)))
           agent-harbor-sidebar--session-events)
  (let ((payload (agent-harbor-test-side-panel-state)))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode payload))
    (princ "\nAH_JSON_END\n")))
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

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let output = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Emacs batch harness")?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(
            "Emacs exited with status {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            stdout,
            stderr
        );
    }
    extract_marked_json(&stdout).with_context(|| {
        format!("extracting marked JSON from Emacs stdout\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

async fn run_standalone_emacs_json(script_stem: &str, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let tmp_root = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_root)
        .with_context(|| format!("creating {}", tmp_root.display()))?;
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let run_dir = tmp_root.join(format!("{script_stem}-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&run_dir).with_context(|| format!("creating {}", run_dir.display()))?;

    let log = run_dir.join(format!("{script_stem}.log"));
    let stdout_path = run_dir.join(format!("{script_stem}.stdout"));
    let stderr_path = run_dir.join(format!("{script_stem}.stderr"));
    let stdout_file = std::fs::File::create(&stdout_path)
        .with_context(|| format!("creating {}", stdout_path.display()))?;
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("creating {}", stderr_path.display()))?;

    let mut command = Command::new("emacs");
    command
        .kill_on_drop(true)
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("--eval")
        .arg(expression)
        .env("TMPDIR", &run_dir)
        .env_remove("AH_DAEMON_URL")
        .env_remove("AH_WEBUI_PID_FILE")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    let mut child = command.spawn().context("spawning standalone Emacs harness")?;
    let status = match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
        Ok(result) => result.context("running standalone Emacs harness")?,
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            write_emacs_log(&log, expression, "timed out after 60s", &stdout, &stderr)?;
            return Err(error).context(format!(
                "standalone Emacs harness timed out after 60s; log: {} ({} bytes)",
                log.display(),
                std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
            ));
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    write_emacs_log(&log, expression, &status.to_string(), &stdout, &stderr)?;

    if !status.success() {
        bail!(
            "Emacs exited with status {}; log: {} ({} bytes)",
            status,
            log.display(),
            std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&stdout).with_context(|| {
        format!(
            "extracting marked JSON from Emacs stdout; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
        )
    })
}

fn write_emacs_log(
    log: &Path,
    expression: &str,
    status: &str,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    std::fs::write(
        log,
        format!(
            "status: {status}\nexpression:\n{expression}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        ),
    )
    .with_context(|| format!("writing Emacs log {}", log.display()))
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let start = stdout.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = stdout[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&stdout[start..end]).context("parsing Emacs JSON payload")
}

fn task_ids(value: &Value) -> Result<Vec<String>> {
    let tasks = value["tasks"]
        .as_array()
        .context("daemon task list response did not contain tasks[]")?;
    tasks
        .iter()
        .map(|task| {
            task["id"]
                .as_str()
                .map(ToOwned::to_owned)
                .context("task did not contain a string id")
        })
        .collect()
}

fn strings_from_array(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("value is not an array")?
        .iter()
        .map(|item| item.as_str().map(ToOwned::to_owned).context("array item is not a string"))
        .collect()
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
