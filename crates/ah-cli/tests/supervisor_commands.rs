// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration-style tests for the `ah supervisor` CLI surface.
//! Each test writes combined stdout+stderr to a unique log file.

#![cfg(unix)]

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::TempDir;

fn write_log(dir: &Path, name: &str, output: &Output) -> PathBuf {
    let path = dir.join(format!("log-{name}.txt"));
    let mut buf = Vec::new();
    buf.extend_from_slice(b"--- STDOUT ---\n");
    buf.extend_from_slice(&output.stdout);
    buf.extend_from_slice(b"\n--- STDERR ---\n");
    buf.extend_from_slice(&output.stderr);
    std::fs::write(&path, buf).expect("write log");
    path
}

fn log_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn extract_session_id(output: &Output, log_path: &Path) -> String {
    let text = String::from_utf8_lossy(&output.stdout);
    for token in text.split_whitespace() {
        if token.starts_with("sup-") {
            return token.trim().to_string();
        }
    }
    panic!(
        "missing supervisor session id in stdout; log={} ({} bytes)",
        log_path.display(),
        log_len(log_path)
    );
}

fn write_minimal_plan(repo_root: &Path) -> PathBuf {
    let plan_dir = repo_root.join("specs").join("Public");
    std::fs::create_dir_all(&plan_dir).expect("create plan dir");
    let plan_path = plan_dir.join("Supervisor-Tests.status.org");
    std::fs::write(
        &plan_path,
        r#"
#+TITLE: Supervisor Tests Status

* Document
  :PROPERTIES:
  :next_steps: Verify supervisor CLI wiring
  :last_updated: 2025-12-28
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Validate supervisor CLI basics
  :related_specs: specs/Public/Long-Horizon-Task-Execution.md
  :END:

  Test-only plan.

* Milestones

** M0: Smoke
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Run `ah supervisor` commands in tests

*** Verification
    - test_name: e2e_supervisor_smoke
      description: Ensures supervisor CLI parses plans and records sessions
      status: pending
"#,
    )
    .expect("write plan");
    plan_path
}

#[test]
fn supervisor_start_dry_run_validates_plan() {
    let repo = TempDir::new().expect("temp repo");
    std::fs::create_dir_all(repo.path().join(".git")).expect("init fake repo");
    let plan_path = write_minimal_plan(repo.path());

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.current_dir(repo.path())
        .args(["supervisor", "start", "--dry-run"])
        .arg(&plan_path);

    let output = cmd.output().expect("run ah");
    let log_path = write_log(
        repo.path(),
        "supervisor_start_dry_run_validates_plan",
        &output,
    );

    assert!(
        output.status.success(),
        "command failed; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("starting_milestone: M0"),
        "missing milestone in output; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );
}

#[test]
fn supervisor_start_runs_command_and_writes_session_state() {
    let repo = TempDir::new().expect("temp repo");
    std::fs::create_dir_all(repo.path().join(".git")).expect("init fake repo");
    let plan_path = write_minimal_plan(repo.path());

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.current_dir(repo.path()).args(["supervisor", "start", "--command", "true"]);
    cmd.arg(&plan_path);

    let output = cmd.output().expect("run ah");
    let log_path = write_log(
        repo.path(),
        "supervisor_start_runs_command_and_writes_session_state",
        &output,
    );

    assert!(
        output.status.success(),
        "command failed; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );

    let session_id = extract_session_id(&output, &log_path);
    let session_path = repo
        .path()
        .join(".ah")
        .join("supervisor")
        .join(&session_id)
        .join("session.json");
    let events_path = repo
        .path()
        .join(".ah")
        .join("supervisor")
        .join(&session_id)
        .join("events.jsonl");
    let output_log_path = repo.path().join(".ah").join("output").join(format!("{session_id}.log"));

    assert!(
        session_path.exists(),
        "missing session.json; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );
    assert!(
        events_path.exists(),
        "missing events.jsonl; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );
    assert!(
        output_log_path.exists(),
        "missing output log file; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );

    let session: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).expect("read session"))
            .expect("parse session.json");
    assert_eq!(
        session.get("status").and_then(|v| v.as_str()),
        Some("completed"),
        "unexpected status in session.json; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );
    assert_eq!(
        session.get("exit_code").and_then(|v| v.as_i64()),
        Some(0),
        "unexpected exit_code in session.json; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );

    let mut status_cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    status_cmd
        .current_dir(repo.path())
        .args(["supervisor", "status", "--json", &session_id]);
    let status_out = status_cmd.output().expect("run status");
    let status_log = write_log(repo.path(), "supervisor_status_json", &status_out);
    assert!(
        status_out.status.success(),
        "status failed; log={} ({} bytes)",
        status_log.display(),
        log_len(&status_log)
    );
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("parse status json");
    assert_eq!(
        status_json.get("status").and_then(|v| v.as_str()),
        Some("completed"),
        "unexpected status output; log={} ({} bytes)",
        status_log.display(),
        log_len(&status_log)
    );
}

#[test]
fn supervisor_start_harbor_config_records_metadata() {
    let repo = TempDir::new().expect("temp repo");
    std::fs::create_dir_all(repo.path().join(".git")).expect("init fake repo");
    let plan_path = write_minimal_plan(repo.path());

    let cfg_dir = repo.path().join("bench").join("terminalbench").join("configs");
    std::fs::create_dir_all(&cfg_dir).expect("create configs dir");
    let cfg_path = cfg_dir.join("fake-harbor-config.json");
    std::fs::write(
        &cfg_path,
        r#"{ "job_name": "fake-job", "jobs_dir": "jobs", "agents": [], "datasets": [] }"#,
    )
    .expect("write harbor config");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.current_dir(repo.path()).args([
        "supervisor",
        "start",
        "--harbor-bin",
        "true",
        "--harbor-config",
    ]);
    cmd.arg(&cfg_path).arg(&plan_path);

    let output = cmd.output().expect("run ah");
    let log_path = write_log(
        repo.path(),
        "supervisor_start_harbor_config_records_metadata",
        &output,
    );

    assert!(
        output.status.success(),
        "command failed; log={} ({} bytes)",
        log_path.display(),
        log_len(&log_path)
    );

    let session_id = extract_session_id(&output, &log_path);
    let session_path = repo
        .path()
        .join(".ah")
        .join("supervisor")
        .join(&session_id)
        .join("session.json");

    let session: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).expect("read session"))
            .expect("parse session.json");

    let harbor = session.get("harbor").cloned().expect("missing harbor metadata");
    assert_eq!(
        harbor.get("job_name").and_then(|v| v.as_str()),
        Some("fake-job")
    );
    assert_eq!(
        harbor.get("jobs_dir").and_then(|v| v.as_str()),
        Some("jobs")
    );
}
