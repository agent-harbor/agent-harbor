// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real recorder + native fake-agent output + daemon AHR + REST + CLI readers.
//! No provider credentials and no long-lived external daemon are required.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use ah_rest_api_contract::SessionEvent;

#[path = "common/daemon_stand_in.rs"]
mod daemon_stand_in;

use daemon_stand_in::services;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The Claude credential the stop-hook cells give their launch. `ah claude
/// --non-interactive` refuses a launch with no Claude authentication at all
/// (`ClaudeAgent`'s preflight); the stand-in agent is a Python script and never
/// sends it anywhere. Supplied, and every other Claude credential variable
/// removed, so the host's environment cannot decide the result: these cells
/// failed on every host without an ambient Claude login once the launch stopped
/// projecting the developer's own (`1dc2eca7f1`), as `session_forks_itself`
/// did (`b0b0bbf11`).
const FAKE_ANTHROPIC_API_KEY: &str = "sk-ant-not-a-real-key";

fn log_output(log: &Path, label: &str, output: &std::process::Output) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
    writeln!(
        file,
        "{label}: status={}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .unwrap();
}

fn initialize_workspace(workspace: &Path) {
    for args in [
        vec!["init", "--initial-branch=activity-test"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(args)
            .reliable_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_fm1_activity_reaches_history_logs_and_conversation() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("ah-home");
    let (_services, url, task, pid, control) = services(&home).await;
    let native = tmp.path().join("codex");
    std::fs::create_dir_all(native.join("sessions")).unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    initialize_workspace(&work);
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl");
    let fixture_text = std::fs::read_to_string(fixture).unwrap();
    let mut lines = fixture_text.lines();
    let mut header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    header["timestamp"] =
        serde_json::json!((chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339());
    header["payload"]["meta"]["cwd"] = serde_json::json!(work);
    let staged = tmp.path().join("rollout.jsonl");
    std::fs::write(
        &staged,
        format!("{}\n{}\n", header, lines.collect::<Vec<_>>().join("\n")),
    )
    .unwrap();
    let id = "direct-fm1-activity";
    let out = home.join("recordings").join(id).join("recording.ahr");
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let output = tokio::time::timeout(Duration::from_secs(45), tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["agent", "record", "--agent-software", "codex", "--headless", "--session-id", id])
        .arg("--task-manager-socket").arg(&task).arg("--out-file").arg(&out)
        .arg("--env").arg(format!("CODEX_HOME={}", native.display()))
        .args(["--", "sh", "-c", "sleep 0.3; cp \"$AH_TEST_ROLLOUT\" \"$CODEX_HOME/sessions/rollout-2026-10-12T00-00-00-fixture.jsonl\"; sleep 2"])
        .env("AH_HOME", &home).env("CODEX_HOME", &native).env("AH_TEST_ROLLOUT", staged)
        .env("AH_DAEMON_PID_FILE", pid).env("AH_DAEMON_CONTROL_SOCK", control)
        .current_dir(&work).kill_on_drop(true).output()).await.unwrap().unwrap();
    let log = std::env::temp_dir().join(format!(
        "direct-session-activity-{}.log",
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&log, [&output.stdout[..], &output.stderr[..]].concat()).unwrap();
    assert!(
        output.status.success(),
        "recorder failed: {}",
        log.display()
    );
    let client = reqwest::Client::new();
    let history: serde_json::Value = client
        .get(format!("{url}/api/v1/sessions/{id}/events/history"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    std::fs::write(
        &log,
        format!(
            "{}\nhistory={history}",
            std::fs::read_to_string(&log).unwrap()
        ),
    )
    .unwrap();
    let events = history["events"].as_array().expect("history events");
    assert!(
        events.iter().any(|event| event["type"] == "tool_use"),
        "history missing tool use: {}",
        log.display()
    );
    assert!(
        events
            .iter()
            .all(|event| event["timestamp"].as_u64().unwrap() > 1_000_000_000_000)
    );
    let logs = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["session", "logs", id, "--remote-server", &url, "--json"])
        .env("AH_HOME", &home)
        .output()
        .await
        .unwrap();
    assert!(
        logs.status.success(),
        "CLI logs: {}",
        String::from_utf8_lossy(&logs.stderr)
    );
    let logs: serde_json::Value = serde_json::from_slice(&logs.stdout).unwrap();
    assert!(
        !logs["items"].as_array().expect("logs list").is_empty(),
        "{logs}"
    );
    let conversation = client
        .get(format!("{url}/api/v1/sessions/{id}/conversation"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        conversation.contains("I executed the echo command"),
        "conversation missing assistant messages: {conversation}"
    );
    let persisted =
        ah_rest_server::ahr_events::reconstruct_session_events(&out.with_file_name("events.ahr"))
            .unwrap();
    assert!(persisted.iter().any(|event| matches!(event, SessionEvent::Log(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_stop_hook_projects_awaiting_input_into_session_show() {
    claude_stop_hook_projects_awaiting_input(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn passthrough_claude_stop_hook_projects_awaiting_input_into_session_show() {
    claude_stop_hook_projects_awaiting_input(true).await;
}

async fn claude_stop_hook_projects_awaiting_input(passthrough: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("ah-home");
    let (_services, url, task, pid, control) = services(&home).await;
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    initialize_workspace(&work);
    let fake = tmp.path().join("claude");
    let stage = tmp.path().join("stage");
    let release = tmp.path().join("release");
    let exit = tmp.path().join("exit");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys, time
if '--version' in sys.argv:
    print('2.1.272 (Claude Code)'); sys.exit(0)
# Claude Code runs the hooks of every settings source, so the process
# settings (`--settings`, which may hold only the status line) add to the
# user's file, where an isolated launch writes its hooks.
documents = []
user_settings = pathlib.Path.home() / '.claude/settings.json'
if user_settings.exists():
    documents.append(json.loads(user_settings.read_text()))
if '--settings' in sys.argv:
    documents.append(json.loads(sys.argv[sys.argv.index('--settings') + 1]))
settings = {{'hooks': {{}}}}
for document in documents:
    for name, groups in document.get('hooks', {{}}).items():
        settings['hooks'].setdefault(name, []).extend(groups)
def hook(name):
    for group in settings.get('hooks', {{}}).get(name, []):
        for entry in group.get('hooks', []):
            subprocess.run(entry['command'], shell=True, input='{{}}', text=True, check=True)
hook('UserPromptSubmit')
hook('Stop')
pathlib.Path({stage:?}).write_text('stopped')
while not pathlib.Path({release:?}).exists(): time.sleep(.05)
hook('UserPromptSubmit')
pathlib.Path({stage:?}).write_text('resumed')
while not pathlib.Path({exit:?}).exists(): time.sleep(.05)
"#,
        stage = stage.to_string_lossy(),
        release = release.to_string_lossy(),
        exit = exit.to_string_lossy()
    );
    ah_test_process_tree::write_executable(&fake, script).unwrap();
    let id = "claude-hook-activity";
    let out = home.join("recordings").join(id).join("recording.ahr");
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let log = std::env::temp_dir().join(format!("claude-stop-hook-{}.log", uuid::Uuid::new_v4()));
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command.args(["agent", "record"]);
    if passthrough {
        command.arg("--passthrough").arg("--session-socket").arg(home.join("view.sock"));
    }
    let mut child = command
        .args([
            "--agent-software",
            "claude",
            "--headless",
            "--session-id",
            id,
        ])
        .arg("--task-manager-socket")
        .arg(&task)
        .arg("--out-file")
        .arg(out)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_ah"))
        .args([
            "claude",
            "--no-record",
            "--no-monitoring",
            "--no-sandbox",
            "--non-interactive",
            "--no-viewer",
            "--working-copy",
            "in-place",
            "hook test",
        ])
        .env("AH_HOME", &home)
        .env("AH_CLAUDE_BINARY", fake)
        .env("ANTHROPIC_API_KEY", FAKE_ANTHROPIC_API_KEY)
        .env("AH_DAEMON_PID_FILE", pid)
        .env("AH_DAEMON_CONTROL_SOCK", control)
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_API_KEY_FILE")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("AH_CLAUDE_CREDENTIALS_JSON_FILE")
        .current_dir(&work)
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::fs::OpenOptions::new().append(true).open(&log).unwrap())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for (marker, awaiting) in [("stopped", true), ("resumed", false)] {
        tokio::time::timeout(Duration::from_secs(40), async {
            loop {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "fake agent exited: {}\n{}",
                    log.display(),
                    std::fs::read_to_string(&log).unwrap_or_default()
                );
                if std::fs::read_to_string(&stage).ok().as_deref() == Some(marker) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("hook stage timed out");
        // Hook acknowledgement precedes the recorder's asynchronous daemon flush.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let show = loop {
            let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
                .args(["session", "show", id, "--remote-server", &url, "--json"])
                .env("AH_HOME", &home)
                .kill_on_drop(true)
                .output()
                .await
                .unwrap();
            log_output(&log, "show", &output);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let show: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            if show["awaiting_input"] == awaiting || tokio::time::Instant::now() >= deadline {
                break show;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(
            show["awaiting_input"],
            awaiting,
            "{show}; log={}",
            log.display()
        );
        std::fs::write(&release, "resume").unwrap();
    }
    std::fs::write(exit, "exit").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[path = "common/private_daemon.rs"]
mod private_daemon;

/// Empty-start ACP: a rejected first turn must settle the detached owner, its
/// report and its notification queue even though the bridge remains alive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_model_error_finishes_session_and_publishes_report_and_monitor_event() {
    let log = std::env::temp_dir().join(format!("acp-direct-failure-{}.log", uuid::Uuid::new_v4()));
    std::fs::write(&log, "Empty-start ACP failure integration\n").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    initialize_workspace(tmp.path());
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let daemon = private_daemon::PrivateDaemon::new(&home);
    let config = home.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let trace = tmp.path().join("acp-requests.jsonl");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys
if '--version' in sys.argv:
    print('2.1.272 (Claude Code)'); sys.exit(0)
assert not any(key in os.environ for key in ('AH_HOME', 'AH_DAEMON_PID_FILE', 'AH_DAEMON_CONTROL_SOCK', 'AH_DAEMON_DB_PATH', 'AH_TASK_MANAGER_DIRECT_SOCKET'))
for line in sys.stdin:
    request = json.loads(line)
    with open({trace:?}, 'a') as trace: trace.write(line)
    method = request.get('method')
    if 'id' not in request: continue
    response = {{'jsonrpc': '2.0', 'id': request['id']}}
    if method == 'initialize':
        response['result'] = {{'protocolVersion': 1, 'agentCapabilities': {{}}, 'authMethods': []}}
    elif method == 'session/new':
        response['result'] = {{'sessionId': 'fake-session'}}
    elif method == 'session/set_model':
        response['result'] = {{}}
    else:
        response['error'] = {{'code': -32000, 'message': '404 not_found_error: model not available for fake account'}}
    print(json.dumps(response), flush=True)
"#,
        trace = trace.to_string_lossy()
    );
    for name in ["claude", "claude-code-acp", "claude-agent-acp"] {
        let executable = bin.join(name);
        ah_test_process_tree::write_executable(&executable, &script).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let command = |args: &[&str]| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        daemon.configure(&mut command);
        command
            .current_dir(tmp.path())
            .env("HOME", &home)
            .env("PATH", &path)
            .env("AH_CLAUDE_BINARY", bin.join("claude"))
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SUPERVISOR_SESSION_ID")
            .env_remove("AH_NOTIFY_SESSION_ID")
            .env_remove("AH_PARENT_SESSION_ID")
            .env_remove("IN_AGENT_SHELL")
            .args(args);
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        command
    };
    // Start the private daemon before the launch is timed. A detached launch
    // brings the local daemon up before it registers its session
    // (`detach::register_launch_session`), and on this fixture's empty home
    // that is a cold start of a debug daemon: both SQLite databases migrated
    // from genesis and every background subsystem started before it signals
    // readiness. Measured at 0dac57104 and at its pre-baad940ab baseline
    // c4dd8fd36 alike, that start is 23-46 s of a 40-56 s launch at load
    // 70-115, and it grows with load, so under a loaded full suite it alone
    // could exhaust the launch's 90 s. With the daemon already up the launch
    // took 4-10 s. The daemon's start is not what this test is about, so it
    // gets its own, generous budget, and the launch's budget measures the
    // launch.
    let warm_up = tokio::time::timeout(
        Duration::from_secs(300),
        command(&["session", "list", "--json"]).output(),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the private daemon did not start within 300 s; daemon log={}",
            daemon.log_file().display()
        )
    })
    .unwrap();
    log_output(&log, "daemon warm-up", &warm_up);
    assert!(
        warm_up.status.success() && daemon.pid_file().exists(),
        "the private daemon must be running before the launch is timed: {}; daemon log={}",
        String::from_utf8_lossy(&warm_up.stderr),
        daemon.log_file().display()
    );
    let output = tokio::time::timeout(
        Duration::from_secs(90),
        command(&[
            "session",
            "new",
            "--agent",
            "claude",
            "--non-interactive",
            "--detach",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--json",
        ])
        .output(),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "`ah session new --detach` did not return within 90 s with the daemon already \
             running; log={} daemon log={}",
            log.display(),
            daemon.log_file().display()
        )
    })
    .unwrap();
    log_output(&log, "launch", &output);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let launched: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = launched["session_id"].as_str().unwrap();
    // Guard also kills the detached owner on an assertion failure, before its
    // isolated daemon is dropped. The marker's start-time check prevents PID reuse.
    struct OwnerCleanup(PathBuf, PathBuf);
    impl Drop for OwnerCleanup {
        fn drop(&mut self) {
            use std::io::Write;
            if let (Ok(mut log), Ok(output)) = (
                std::fs::OpenOptions::new().append(true).open(&self.1),
                std::fs::read(self.0.join("detached-run.log")),
            ) {
                let _ = log.write_all(&output);
            }
            if ah_cli::detach::owner_marker_names_a_live_process(&self.0) {
                if let Ok(marker) =
                    std::fs::read_to_string(ah_cli::detach::owner_marker_path(&self.0))
                {
                    if let Some(pid) = marker.split_whitespace().next() {
                        let _ = std::process::Command::new("kill").arg(pid).status();
                    }
                }
            }
        }
    }
    let _owner = OwnerCleanup(home.join("detached-runs").join(id), log.clone());
    // The bridge's ACP session exists once the agent has answered
    // `session/new`; the first prompt below is sent to it.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let text = std::fs::read_to_string(&trace).unwrap_or_default();
            if text.contains("session/new") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the ACP launch never opened its agent session; log={}",
            log.display()
        )
    });
    let requests: Vec<serde_json::Value> = std::fs::read_to_string(&trace)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // No model was requested, so none is selected: the agent keeps its own
    // default (specs/Model-Selection.md, b21c81ff0f). This test used to wait
    // for the `session/set_model` the retired quality-first policy sent.
    assert!(
        requests.iter().all(|request| request["method"] != "session/set_model"),
        "a launch that requested no model must not select one; log={}",
        log.display()
    );
    let prompt = command(&["session", "prompt", id, "First prompt title\nmore detail"])
        .output()
        .await
        .unwrap();
    log_output(&log, "prompt", &prompt);
    assert!(
        prompt.status.success(),
        "{}",
        String::from_utf8_lossy(&prompt.stderr)
    );
    let report_path = home.join("session-reports").join(format!("{id}.json"));
    let report = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let report = std::fs::read(&report_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
            if let Some(report) = report.filter(|report| report["state"] == "finished") {
                break report;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "failed turn must publish its report without session stop; log={}",
            log.display()
        )
    });
    assert_eq!(report["outcome"], "failed");
    assert!(
        report["failure"].as_str().unwrap().contains("404 not_found_error"),
        "{report}"
    );
    let show = command(&["session", "show", id, "--json"]).output().await.unwrap();
    log_output(&log, "show", &show);
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let show: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    // No model was requested and none was selected. The REST contract shows
    // that as the sentinel `default` ("The value `default` ... means no
    // request", specs/Model-Selection.md), never as a model Agent Harbor
    // picked.
    assert_eq!(show["agent"]["model"], "default", "{show}");
    let db = ah_local_db::Database::open_sqlite_path(
        &home.join("daemon.sqlite"),
        &ah_local_db::PoolConfig::default(),
    )
    .await
    .unwrap();
    let tenant = ah_local_db::TenantContext::default();
    let row = ah_local_db::SessionStore::new(db.pool(), &tenant)
        .get(id)
        .await
        .unwrap()
        .unwrap();
    let stored: serde_json::Value =
        serde_json::from_str(row.agent_config.as_deref().unwrap()).unwrap();
    assert_eq!(
        stored["model"],
        "default",
        "persisted metadata records the no-request sentinel, not a model; log={}",
        log.display()
    );
    assert_eq!(show["status"], "failed", "{show}");
    assert!(show["failure_reason"].as_str().unwrap().contains("404 not_found_error"));
    assert_eq!(show["task"]["prompt"], "First prompt title");
    let monitor = command(&["agent", "monitor", "--session", id]).output().await.unwrap();
    log_output(&log, "monitor", &monitor);
    assert!(
        monitor.status.success(),
        "{}",
        String::from_utf8_lossy(&monitor.stderr)
    );
    assert!(String::from_utf8_lossy(&monitor.stdout).contains("session.finished"));
}

/// How the stand-in agent of [`foreground_exit_reason_case`] ends.
enum AgentEnd {
    /// `exit <code>`.
    Status(u8),
    /// The agent's shell kills itself with `SIGTERM`.
    SigTerm,
}

/// A foreground direct launch (`ah claude`, no `--detach`) whose agent exits
/// non-zero, measured through `ah session show` and `--json` show and list:
/// nobody stopped it, so it crashed and the session settles `interrupted`,
/// not `failed` (`specs/Session-Activity-States.md` § How an execution ends,
/// decision 2), and its `failure_reason` says why
/// (`specs/REST-Service/API.md` § "List Sessions", `failure_reason`). Before
/// the fix the only trace was the `[exit] status=N` log line
/// (`issues/2026-10-31-ah-session-show-gives-no-reason-for-a-session-whose-agent-exited-non-zero.org`).
///
/// The agent is a shell script behind `AH_CLAUDE_BINARY`; the daemon is a
/// private one ([`private_daemon::PrivateDaemon`]).
async fn foreground_exit_reason_case(name: &str, end: AgentEnd, expected_reason: &str) {
    let log = std::env::temp_dir().join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
    std::fs::write(&log, format!("{name}\n")).unwrap();
    // Short and under /tmp: the private daemon's sockets live below it.
    let tmp = tempfile::Builder::new().prefix("ah-xr-").tempdir_in("/tmp").unwrap();
    let work = tmp.path().join("work");
    let home = tmp.path().join("h");
    let bin = tmp.path().join("bin");
    for dir in [&work, &home, &bin] {
        std::fs::create_dir_all(dir).unwrap();
    }
    initialize_workspace(&work);
    let daemon = private_daemon::PrivateDaemon::new(&home);
    let ids = tmp.path().join("session-ids");
    let ending = match end {
        AgentEnd::Status(code) => format!("exit {code}"),
        AgentEnd::SigTerm => "kill -TERM $$; sleep 30".to_string(),
    };
    ah_test_process_tree::write_executable(
        bin.join("claude"),
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '2.1.272 (Claude Code)'; exit 0 ;; esac\n\
             printf '%s\\n' \"$AH_SESSION_ID\" >> {ids}\n\
             echo 'stand-in agent ending'\n\
             {ending}\n",
            ids = ids.display(),
        ),
    )
    .unwrap();
    let command = |args: &[&str]| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        daemon.configure(&mut command);
        command
            .current_dir(&work)
            .env("HOME", tmp.path())
            .env("AH_CLAUDE_BINARY", bin.join("claude"))
            .env("ANTHROPIC_API_KEY", FAKE_ANTHROPIC_API_KEY)
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY_FILE")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("AH_CLAUDE_CREDENTIALS_JSON_FILE")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SUPERVISOR_SESSION_ID")
            .env_remove("AH_NOTIFY_SESSION_ID")
            .env_remove("AH_PARENT_SESSION_ID")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_RECORD_OUT_FILE")
            .env_remove("IN_AGENT_SHELL")
            .stdin(std::process::Stdio::null())
            .args(args);
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        command
    };
    // The daemon's cold start is not what this case measures; see
    // `acp_model_error_finishes_session_and_publishes_report_and_monitor_event`.
    let warm_up = tokio::time::timeout(
        Duration::from_secs(300),
        command(&["session", "list", "--json"]).output(),
    )
    .await
    .unwrap_or_else(|_| panic!("the private daemon did not start; log={}", log.display()))
    .unwrap();
    log_output(&log, "daemon warm-up", &warm_up);
    assert!(
        warm_up.status.success(),
        "daemon warm-up failed; log={} daemon log={}",
        log.display(),
        daemon.log_file().display()
    );
    let launch = tokio::time::timeout(
        Duration::from_secs(120),
        command(&[
            "claude",
            "--no-viewer",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--home-isolation",
            "host",
            "--",
            "--no-such-flag",
        ])
        .output(),
    )
    .await
    .unwrap_or_else(|_| panic!("the foreground launch did not end; log={}", log.display()))
    .unwrap();
    log_output(&log, "launch", &launch);
    assert!(
        !launch.status.success(),
        "a launch whose agent failed must not succeed; log={}",
        log.display()
    );
    let id = std::fs::read_to_string(&ids)
        .ok()
        .and_then(|text| text.lines().next().map(str::to_owned))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("the stand-in agent never ran; log={}", log.display()));

    // The launch has returned, but the daemon applies the recorder's last
    // frames asynchronously: poll until the session has settled.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let show = loop {
        let output = command(&["session", "show", &id, "--json"]).output().await.unwrap();
        log_output(&log, "show --json", &output);
        let show: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null);
        if (show["status"] == "interrupted" && show["failure_reason"].is_string())
            || tokio::time::Instant::now() >= deadline
        {
            break show;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let logs = command(&["session", "logs", &id]).output().await.unwrap();
    log_output(&log, "logs", &logs);
    assert_eq!(
        show["status"],
        "interrupted",
        "{show}; log={}",
        log.display()
    );
    assert_eq!(
        show["failure_reason"].as_str(),
        Some(expected_reason),
        "`ah session show --json` must carry why the agent exited; log={}",
        log.display()
    );
    let text = command(&["session", "show", &id]).output().await.unwrap();
    log_output(&log, "show", &text);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.lines().any(|line| line == format!("Failure:   {expected_reason}")),
        "`ah session show` must print the failure reason; log={}",
        log.display()
    );
    let list = command(&["session", "list", "--json"]).output().await.unwrap();
    log_output(&log, "list --json", &list);
    let list: serde_json::Value =
        serde_json::from_slice(&list.stdout).unwrap_or(serde_json::Value::Null);
    let listed = list["items"]
        .as_array()
        .or_else(|| list.as_array())
        .and_then(|items| items.iter().find(|item| item["id"] == id.as_str()))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    assert_eq!(
        listed["failure_reason"].as_str(),
        Some(expected_reason),
        "`ah session list --json` must carry why the agent exited; log={}",
        log.display()
    );
}

/// An agent that exits with status 1 (an unknown flag, in the issue).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_foreground_launch_whose_agent_exits_non_zero_says_why() {
    foreground_exit_reason_case(
        "foreground-exit-status",
        AgentEnd::Status(1),
        "agent exited with status 1",
    )
    .await;
}

/// An agent whose shell is ended by `SIGTERM` it sent itself: nobody stopped
/// it, so it is `interrupted` too, and the reason names the signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_foreground_launch_whose_agent_is_killed_says_which_signal() {
    foreground_exit_reason_case(
        "foreground-exit-signal",
        AgentEnd::SigTerm,
        "agent exited with status 143 (SIGTERM)",
    )
    .await;
}

/// A direct `ah claude` launch in the `ai --ah-lite` composition (host HOME,
/// `--home-isolation host`; `specs/CLI/direct-launchers.md` "Host-home
/// launches") whose Claude transcript lands where Claude Code writes it,
/// `$HOME/.claude/projects/<slug>/<id>.jsonl`, must deliver the transcript's
/// content (user input, tool use, tool result) to the daemon's event store.
///
/// Only the LLM/agent is faked: a script behind `AH_CLAUDE_BINARY` that writes
/// the recorded Claude transcript fixture. The `ah` launcher, recorder,
/// aggregator and AHR reader are the real ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_claude_host_home_launch_content_reaches_local_event_store() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("ah-home");
    let host_home = tmp.path().join("host-home");
    std::fs::create_dir_all(&host_home).unwrap();
    let (_services, _url, _task, pid, control) = services(&home).await;
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    initialize_workspace(&work);
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-tui/tests/fixtures/dual_ui/claude.session.jsonl");
    let fake = tmp.path().join("claude");
    // Mirrors Claude Code: transcript under $HOME/.claude/projects/<cwd slug>/.
    let script = format!(
        r#"#!/usr/bin/env python3
import datetime, json, os, pathlib, sys, time
if '--version' in sys.argv:
    print('2.1.272 (Claude Code)'); sys.exit(0)
time.sleep(0.5)
cwd = os.getcwd()
base = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)
project = pathlib.Path(os.environ.get('CLAUDE_CONFIG_DIR') or pathlib.Path.home() / '.claude') / 'projects' / cwd.replace('/', '-')
project.mkdir(parents=True, exist_ok=True)
out = project / 'fake-claude-session.jsonl'
with out.open('w') as f:
    for i, line in enumerate(pathlib.Path({fixture:?}).read_text().splitlines()):
        row = json.loads(line)
        row['cwd'] = cwd
        row['timestamp'] = (base + datetime.timedelta(seconds=i)).isoformat()
        f.write(json.dumps(row) + '\n')
        f.flush()
        time.sleep(0.2)
time.sleep(3)
"#,
        fixture = fixture.to_string_lossy()
    );
    ah_test_process_tree::write_executable(&fake, script).unwrap();
    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/direct-session-activity");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join(format!(
        "direct-claude-content-{}.log",
        uuid::Uuid::new_v4()
    ));
    let output = tokio::time::timeout(
        Duration::from_secs(90),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
            .args([
                "claude",
                "--non-interactive",
                "--no-viewer",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--fs-snapshots",
                "disable",
                "--home-isolation",
                "host",
                "content test",
            ])
            .env("HOME", &host_home)
            // The launcher resolves the caller's home from the passwd database; this
            // test-only override (`ah_core::user_home::AH_TEST_HOME_ENV`) points it at
            // the fixture home the stand-in agent writes to.
            .env("_AH_TEST_HOME", &host_home)
            .env("AH_HOME", &home)
            .env("AH_CLAUDE_BINARY", &fake)
            .env("ANTHROPIC_API_KEY", FAKE_ANTHROPIC_API_KEY)
            .env("AH_DAEMON_PID_FILE", pid)
            .env("AH_DAEMON_CONTROL_SOCK", control)
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY_FILE")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("AH_CLAUDE_CREDENTIALS_JSON_FILE")
            .current_dir(&work)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    std::fs::write(
        &log,
        format!(
            "status={}\nstdout={}\nstderr={}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .unwrap();
    let recordings = home.join("recordings");
    let mut dirs: Vec<String> = std::fs::read_dir(&recordings)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    dirs.sort();
    let id = dirs
        .iter()
        .find(|d| recordings.join(d).join("events.ahr").exists())
        .unwrap_or_else(|| {
            panic!(
                "no session wrote events.ahr; dirs={dirs:?}; log={}",
                log.display()
            )
        })
        .clone();
    let persisted = ah_rest_server::ahr_events::reconstruct_session_events(
        &recordings.join(&id).join("events.ahr"),
    )
    .unwrap();
    let kinds: Vec<String> = persisted
        .iter()
        .map(|e| serde_json::to_value(e).unwrap()["type"].as_str().unwrap_or("?").to_owned())
        .collect();
    for wanted in ["user_input", "tool_use", "tool_result"] {
        assert!(
            kinds.iter().any(|k| k == wanted),
            "daemon event store (events.ahr of {id}) missing `{wanted}`; kinds={kinds:?}; log={}",
            log.display()
        );
    }
}
