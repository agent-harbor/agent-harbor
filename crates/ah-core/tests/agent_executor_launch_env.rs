// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runs the launch the executor prepares against a stub `ah`, exactly as
//! prepared, rather than only inspecting its argv: the argv and environment
//! `GenericLocalTaskManager::prepare_session` returns (`PreparedSession`),
//! which the multiplexer driver spawns, its argv built by
//! `AgentExecutor::get_agent_command_with_options`.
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
//! The command runs with the prepared environment and nothing else
//! (`env_clear`), so a task variable the stub reports was passed by the
//! executor, not by this test or the environment it runs in. (A multiplexer
//! pane gets `PreparedSession::env` on top of its server's environment, which
//! does not carry the task's variables either.)
//!
//! Each run writes the generated argv, the names of the prepared variables,
//! the command's stderr and the stub's report to its own log file under the
//! system temporary directory (`ah-core-test-logs/<test>.log`), which outlives
//! the test's scratch directory; a failing assertion prints its path.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_core::agent_executor::AgentExecutionConfig;
use ah_core::task_manager::{StartingPoint, TaskLaunchParams, TaskManager};
use ah_core::{LocalTaskManager, WorkingCopyMode};
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentOutputConfig, AgentSoftware, AgentSoftwareBuild,
    AgentUiStyle,
};
use ah_process_output::ReliableOutput;

/// A value that `--agent-flags`' whitespace splitting would have broken.
const SPACED_VALUE: &str = "two words = and an equals sign";
/// A credential: it must reach the agent, and must never be on any argv.
const SECRET_VALUE: &str = "sk-stub-secret-must-not-enter-argv";

/// The stub `ah`. `$1 $2 == agent record`: skip the recorder's own options up
/// to `--` and exec the recorded command (which inherits this environment, as
/// the real recorder's PTY child does). `agent start` and `acp client` are the
/// launch commands of agents without a direct launcher and of the ACP route;
/// anything else is a direct launcher, which refuses `--agent-flags` as clap
/// does for `CommonAgentFlags`. Each reports the command it ran as, every argv
/// element and the environment to `report`.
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
if {{ [ "$1" = agent ] && [ "$2" = start ]; }} || {{ [ "$1" = acp ] && [ "$2" = client ]; }}; then
  launcher="$1 $2"
  shift 2
else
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
fi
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

/// The three commands `get_agent_command_with_options` can start an agent
/// with; each must receive the task's environment the same way.
#[derive(Clone, Copy)]
enum Route {
    /// `ah codex …`: a direct launcher.
    DirectLauncher,
    /// `ah agent start --agent cloud-codex …`: an agent with no direct launcher.
    AgentStart,
    /// `ah acp client …`: an ACP agent under the Agent Harbor UI.
    AcpClient,
}

impl Route {
    /// What the stub reports as `launcher=` for this route.
    fn launcher(self) -> &'static str {
        match self {
            Route::DirectLauncher => "codex",
            Route::AgentStart => "agent start",
            Route::AcpClient => "acp client",
        }
    }

    fn choice(self) -> AgentChoice {
        let software = match self {
            Route::AgentStart => AgentSoftware::CloudCodex,
            Route::DirectLauncher | Route::AcpClient => AgentSoftware::Codex,
        };
        let acp_stdio_launch_command = matches!(self, Route::AcpClient).then(|| AcpLaunchCommand {
            binary: PathBuf::from("stub-acp-agent"),
            args: vec!["acp".to_string()],
        });
        AgentChoice {
            agent: AgentSoftwareBuild {
                software,
                version: "latest".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command,
            tier: None,
        }
    }

    /// The ACP route is taken only under the Agent Harbor UI style.
    fn output_config(self) -> AgentOutputConfig {
        AgentOutputConfig {
            agent_ui_style: match self {
                Route::AcpClient => AgentUiStyle::Ah,
                Route::DirectLauncher | Route::AgentStart => AgentUiStyle::default(),
            },
            ..AgentOutputConfig::default()
        }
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

/// Prepare the launch of a task with [`task_env`] on `route` through the real
/// executor path (`prepare_session` of a local task manager with its own
/// database and `AH_HOME` in the scratch directory), run exactly what it
/// prepared against the stub, and return the stub's report.
async fn run_prepared_launch(test_name: &str, route: Route, record: bool) -> Run {
    let scratch = tempfile::TempDir::new().expect("tempdir");
    let temp = scratch.path();
    let report = temp.join("stub-report.txt");
    let log_dir = std::env::temp_dir().join("ah-core-test-logs");
    std::fs::create_dir_all(&log_dir).expect("create test log dir");
    let log = log_dir.join(format!("{test_name}.log"));
    let ah = write_stub_ah(temp, &report);
    let _ah_bin = RestoreEnv::set("AH_BIN", &ah);
    let ah_home = temp.join("ah-home");
    std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
    let _ah_home = RestoreEnv::set("AH_HOME", &ah_home);

    let model = route.choice();
    let params = TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: temp.to_string_lossy().to_string(),
            branch: "main".to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("stub launch".to_string())
        .agents(vec![model])
        .task_id(format!("task-{test_name}"))
        .record(record)
        .record_output(false)
        .headless(true)
        .output_config(route.output_config())
        .environment_variables(task_env())
        .build()
        .expect("task launch params");

    let manager = LocalTaskManager::new_with_db_path(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        None,
        &format!("sqlite:{}", temp.join("task-manager.sqlite").display()),
    )
    .await
    .expect("create the local task manager");
    let prepared = manager
        .prepare_session(params)
        .await
        .unwrap_or_else(|error| panic!("prepare_session must succeed: {error}"));
    let argv: Vec<String> = prepared
        .agent_argv
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    // Exactly the prepared launch: its argv, in its working directory, with
    // its environment and nothing else.
    let output = Command::new(&prepared.agent_argv[0])
        .args(&prepared.agent_argv[1..])
        .env_clear()
        .envs(prepared.env.iter().map(|(key, value)| (key.as_str(), value.as_str())))
        .current_dir(&prepared.working_dir)
        .reliable_output()
        .expect("run the prepared launch against the stub");
    let report_text = std::fs::read_to_string(&report).unwrap_or_default();
    let env_names: Vec<&str> = prepared.env.iter().map(|(key, _)| key.as_str()).collect();
    std::fs::write(
        &log,
        format!(
            "argv: {argv:?}\nprepared env names: {env_names:?}\nstatus: {}\n\
             --- stderr ---\n{}\n--- stub report ---\n{report_text}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        ),
    )
    .expect("write test log");
    assert!(
        output.status.success(),
        "the prepared command must parse and run; status {}, log {} ({} bytes)",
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

fn assert_task_env_reached_the_launcher(run: &Run, route: Route) {
    let log = run.log.display();
    assert_eq!(
        run.lines("launcher=").collect::<Vec<_>>(),
        [route.launcher()],
        "the launch command must run once; log {log}"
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
        "no --agent-flags on the launch command; log {log}"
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

#[tokio::test]
#[serial_test::serial(env)]
async fn agent_executor_unrecorded_launcher_gets_task_env_through_child_environment() {
    let route = Route::DirectLauncher;
    let run = run_prepared_launch("unrecorded_launcher_task_env", route, false).await;
    assert_eq!(
        run.lines("recorder=").count(),
        0,
        "log {}",
        run.log.display()
    );
    assert_task_env_reached_the_launcher(&run, route);
}

#[tokio::test]
#[serial_test::serial(env)]
async fn agent_executor_recorded_launcher_gets_task_env_through_child_environment() {
    let route = Route::DirectLauncher;
    let run = run_prepared_launch("recorded_launcher_task_env", route, true).await;
    assert_eq!(
        run.lines("recorder=").count(),
        1,
        "a recorded launch runs under the recorder; log {}",
        run.log.display()
    );
    assert_task_env_reached_the_launcher(&run, route);
}

/// An agent with no direct launcher starts as `ah agent start`, which does
/// define `--agent-flags` but splits it on whitespace and accepts it once:
/// the environment is its channel too.
#[tokio::test]
#[serial_test::serial(env)]
async fn agent_executor_agent_start_gets_task_env_through_child_environment() {
    for record in [false, true] {
        let route = Route::AgentStart;
        let run = run_prepared_launch(
            &format!("agent_start_task_env_record_{record}"),
            route,
            record,
        )
        .await;
        assert_eq!(
            run.lines("recorder=").count(),
            usize::from(record),
            "log {}",
            run.log.display()
        );
        assert_task_env_reached_the_launcher(&run, route);
    }
}

/// An ACP agent under the Agent Harbor UI starts as `ah acp client`.
#[tokio::test]
#[serial_test::serial(env)]
async fn agent_executor_acp_client_gets_task_env_through_child_environment() {
    for record in [false, true] {
        let route = Route::AcpClient;
        let run = run_prepared_launch(
            &format!("acp_client_task_env_record_{record}"),
            route,
            record,
        )
        .await;
        assert_eq!(
            run.lines("recorder=").count(),
            usize::from(record),
            "log {}",
            run.log.display()
        );
        assert_task_env_reached_the_launcher(&run, route);
    }
}
