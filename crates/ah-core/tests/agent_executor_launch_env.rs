// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runs the command [`AgentExecutor::get_agent_command_with_options`] builds,
//! with the environment [`AgentExecutor::agent_command_env`] gives it, against
//! a stub `ah`, rather than only inspecting its argv.
//!
//! The stub models the parse contract that matters here: a direct launcher
//! (`ah codex …`, `CommonAgentFlags`) has no `--agent-flags` option and clap
//! refuses it ("unexpected argument '--agent-flags' found",
//! `specs/CLI/direct-launchers.md`), while `ah agent record … -- CMD…` runs
//! the recorded command with its own environment inherited. A task's
//! environment variables therefore have to reach the agent through the child
//! process's environment, never through argv (HL2; an argv value would also
//! show a credential in a process listing).
//!
//! Each run writes the generated argv, the command's stderr and the stub's
//! report to its own log file under the system temporary directory
//! (`ah-core-test-logs/<test>.log`), which outlives the test's scratch
//! directory; a failing assertion prints its path.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_core::WorkingCopyMode;
use ah_core::agent_executor::{AgentCommandContext, AgentExecutionConfig, AgentExecutor};
use ah_core::task_manager::{StartingPoint, TaskLaunchParams};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;

/// A value that `--agent-flags`' whitespace splitting would have broken.
const SPACED_VALUE: &str = "two words = and an equals sign";
/// A credential: it must reach the agent, and must never be on any argv.
const SECRET_VALUE: &str = "sk-stub-secret-must-not-enter-argv";

/// The stub `ah`. `$1 $2 == agent record`: skip the recorder's own options up
/// to `--` and exec the recorded command (which inherits this environment, as
/// the real recorder's PTY child does). Anything else is a launcher: refuse
/// `--agent-flags` as clap does for `CommonAgentFlags`, otherwise report the
/// launcher name, every argv element and the environment to `report`.
fn write_stub_ah(dir: &Path, report: &Path) -> PathBuf {
    let script = format!(
        r#"#!/bin/sh
report='{report}'
if [ "$1" = agent ] && [ "$2" = record ]; then
  shift 2
  while [ $# -gt 0 ] && [ "$1" != -- ]; do shift; done
  if [ $# -eq 0 ]; then
    echo "stub recorder: no -- before the recorded command" >&2
    exit 2
  fi
  shift
  echo "recorder=ran" >> "$report"
  exec "$@"
fi
launcher="$1"
shift
for arg in "$@"; do
  case "$arg" in
    --agent-flags|--agent-flags=*)
      echo "error: unexpected argument '--agent-flags' found" >&2
      exit 2
      ;;
  esac
done
echo "launcher=$launcher" >> "$report"
for arg in "$@"; do
  echo "argv=$arg" >> "$report"
done
env | sed 's/^/env=/' >> "$report"
exit 0
"#,
        report = report.display()
    );
    let path = dir.join("ah");
    std::fs::write(&path, script).expect("write stub ah");
    let mut perms = std::fs::metadata(&path).expect("stub metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod stub ah");
    path
}

/// Restores an environment variable of this test process on drop.
struct RestoreEnv {
    key: &'static str,
    value: Option<std::ffi::OsString>,
}

impl RestoreEnv {
    fn set(key: &'static str, value: &Path) -> Self {
        let old = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, value: old }
    }
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match &self.value {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn codex_choice() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }
}

fn task_env() -> Vec<(String, String)> {
    vec![
        ("AH_STUB_TASK_PLAIN".to_string(), "plain-value".to_string()),
        ("AH_STUB_TASK_SPACED".to_string(), SPACED_VALUE.to_string()),
        ("AH_STUB_TASK_SECRET".to_string(), SECRET_VALUE.to_string()),
    ]
}

/// What the stub reported, and the log it is kept in.
struct Run {
    log: PathBuf,
    argv: Vec<String>,
    report: String,
}

impl Run {
    fn lines<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.report.lines().filter_map(move |line| line.strip_prefix(prefix))
    }

    fn env_value(&self, key: &str) -> Option<&str> {
        self.lines("env=").find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
    }
}

/// Build the command for a Codex task with [`task_env`], run it against the
/// stub with the executor's launch environment, and return the stub's report.
fn run_generated_command(test_name: &str, record: bool) -> Run {
    let scratch = tempfile::TempDir::new().expect("tempdir");
    let temp = scratch.path();
    let report = temp.join("stub-report.txt");
    let log_dir = std::env::temp_dir().join("ah-core-test-logs");
    std::fs::create_dir_all(&log_dir).expect("create test log dir");
    let log = log_dir.join(format!("{test_name}.log"));
    let ah = write_stub_ah(temp, &report);
    let _ah_bin = RestoreEnv::set("AH_BIN", &ah);

    let model = codex_choice();
    let params = TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: temp.to_string_lossy().to_string(),
            branch: "main".to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("stub launch".to_string())
        .agents(vec![model.clone()])
        .task_id(format!("task-{test_name}"))
        .record(record)
        .record_output(false)
        .headless(true)
        .environment_variables(task_env())
        .build()
        .expect("task launch params");

    let executor = AgentExecutor::new(AgentExecutionConfig {
        config_file: None,
        mcp_config_path: None,
        recording_disabled: false,
    });
    let argv = executor
        .get_agent_command_with_options(
            &params,
            &model,
            AgentCommandContext {
                session_id: &format!("sess-{test_name}"),
                cwd: Some(temp),
                snapshot_id: None,
                task_manager_socket_path: record.then_some("/tmp/stub-task-manager.sock"),
                session_socket_path: None,
            },
        )
        .expect("command args");

    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .envs(AgentExecutor::agent_command_env(&params))
        .current_dir(temp)
        .reliable_output()
        .expect("run generated command against the stub");
    let report_text = std::fs::read_to_string(&report).unwrap_or_default();
    std::fs::write(
        &log,
        format!(
            "argv: {argv:?}\nstatus: {}\n--- stderr ---\n{}\n--- stub report ---\n{report_text}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        ),
    )
    .expect("write test log");
    assert!(
        output.status.success(),
        "the generated command must parse and run; status {}, log {} ({} bytes)",
        output.status,
        log.display(),
        std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0),
    );
    Run {
        log,
        argv,
        report: report_text,
    }
}

fn assert_task_env_reached_the_launcher(run: &Run) {
    let log = run.log.display();
    assert_eq!(
        run.lines("launcher=").collect::<Vec<_>>(),
        ["codex"],
        "the direct launcher must run once; log {log}"
    );
    for (key, value) in task_env() {
        assert_eq!(
            run.env_value(&key),
            Some(value.as_str()),
            "{key} must reach the launcher through its environment, unsplit; log {log}"
        );
    }
    assert!(
        !run.argv
            .iter()
            .any(|arg| arg == "--agent-flags" || arg.starts_with("--agent-flags=")),
        "no --agent-flags on a direct launcher's command; log {log}"
    );
    for (_, value) in task_env() {
        assert!(
            !run.argv.iter().any(|arg| arg.contains(&value)),
            "task environment values must not be on the generated argv; log {log}"
        );
        assert!(
            !run.lines("argv=").any(|arg| arg.contains(&value)),
            "task environment values must not be on the launcher's argv; log {log}"
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn agent_executor_unrecorded_launcher_gets_task_env_through_child_environment() {
    let run = run_generated_command("unrecorded_launcher_task_env", false);
    assert_eq!(
        run.lines("recorder=").count(),
        0,
        "log {}",
        run.log.display()
    );
    assert_task_env_reached_the_launcher(&run);
}

#[test]
#[serial_test::serial(env)]
fn agent_executor_recorded_launcher_gets_task_env_through_child_environment() {
    let run = run_generated_command("recorded_launcher_task_env", true);
    assert_eq!(
        run.lines("recorder=").count(),
        1,
        "a recorded launch runs under the recorder; log {}",
        run.log.display()
    );
    assert_task_env_reached_the_launcher(&run);
}
