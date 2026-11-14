// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry-Observability-Export M3 on the headless passthrough
//! recorder: `execute_with_passthrough_api` — the path every
//! REST-launched session records through — exports its `ah.session` →
//! `ah.turn` → `ah.command_exec` trace under `AH_TRACEPARENT` and hands
//! its current turn to the request capture.
//!
//! Stand-ins, and why:
//! - The OTLP collector is the in-process `OtlpHttpReceiver`: tests have
//!   no network or vendor account, and what it decodes is what the real
//!   exporter sent over a real socket.
//! - The request capture is the test itself, accepting the recorder's
//!   connection on the notification socket and reading the frames it
//!   writes there: a real `llm-api-proxy` would add a provider upstream
//!   and change nothing about the frames (the proxy's side of the
//!   hand-off is `llm-api-proxy`'s `recorder_turn_handoff` test).
//! - The command-trace shim is the test writing `CommandStart` /
//!   `CommandEnd` frames to the recorder's real command-trace bridge
//!   socket, exactly as the shim frames them: the shim's cdylib is not a
//!   dependency of this crate's tests, and a frame names the agent as
//!   its parent only if the agent really is that process.
//!
//! Everything else is the production path: the real recorder with a real
//! PTY child, its hook IPC socket, its live Anti-Halting Monitor's
//! command-trace bridge, and the scrubbing emitter and exporter.

use super::*;
use ah_otel::test_support::{
    OtlpHttpReceiver, TestLog, span_attribute, span_int_attribute, span_string_attribute,
};
use ssz::{Decode as _, Encode as _};
use tokio::io::AsyncReadExt as _;

const PATIENCE: Duration = Duration::from_secs(30);
const SECRET: &str = "ghp_secret123";
/// The traced command's pid: no such process needs to exist, only its
/// parent must be the agent.
const COMMAND_PID: u32 = 3_999_999;

/// Restores an environment variable when the test ends (nextest runs
/// each test in its own process; this keeps a plain `cargo test` honest).
struct EnvRestore(&'static str, Option<std::ffi::OsString>);

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match self.1.take() {
            Some(value) => std::env::set_var(self.0, value),
            None => std::env::remove_var(self.0),
        }
    }
}

/// A POSIX shell to record as the agent that the recorder will give the
/// command-trace shim, so the live Anti-Halting Monitor starts its
/// command-trace bridge and exports `AH_CMDTRACE_SOCKET` to it.
///
/// The recorder starts no bridge for an agent it may not inject the shim
/// into (`execute_with_passthrough_api`, `passthrough_image_blocker`), and
/// on macOS whether that holds for Apple's own shells is the kernel's
/// per-version decision: `/bin/sh` is an `arm64e` image, and since macOS
/// 26.5.1 the kernel runs it with pointer authentication enabled, so dyld
/// would terminate it with the `arm64` shim inserted
/// (`specs/Command-Execution-Tracing.md` § 7; measured in
/// `exec_image_compat`'s system-tools test). So the shell is chosen by the
/// recorder's own verdict ([`ah_agents::recorded_image_blocker`]) rather
/// than hardcoded: `/bin/sh` wherever it can take the shim (always off
/// macOS), else the development shell's `sh` or `bash` from `PATH`.
fn shim_injectable_shell() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::iter::once(PathBuf::from("/bin/sh"))
        .chain(std::env::split_paths(&path).flat_map(|dir| [dir.join("sh"), dir.join("bash")]))
        .find(|shell| {
            shell.is_file() && ah_agents::recorded_image_blocker(&shell.to_string_lossy()).is_none()
        })
        .unwrap_or_else(|| {
            panic!(
                "no shell the command-trace shim can be injected into: /bin/sh cannot take \
                 it here, and no other sh or bash is on PATH; run inside the development \
                 shell"
            )
        })
}

fn emitter(receiver: &OtlpHttpReceiver) -> ah_otel::TelemetryEmitter {
    let config: ah_config_types::telemetry::OtelConfig =
        serde_json::from_value(serde_json::json!({
            "enabled": true,
            "endpoint": receiver.endpoint(),
            "protocol": "otlp-http",
            "scheduled_delay_ms": 50,
            "export_timeout_ms": 5000,
            "include_command_args": true,
        }))
        .expect("valid [telemetry.otel]");
    let settings = ah_otel::ExporterSettings::from_config(&config, |_| None).expect("settings");
    ah_otel::TelemetryEmitter::new(
        ah_otel::ExportPipeline::start(settings).expect("pipeline"),
        ah_recorder::telemetry::recorder_telemetry_shield(),
        ah_otel::ContentPolicy::from_config(&config),
    )
}

/// Read one length-prefixed SSZ frame the recorder wrote to the capture.
async fn read_turn_context(stream: &mut ah_ipc::BoxedIpcStream) -> String {
    loop {
        let mut len = [0u8; 4];
        stream.read_exact(&mut len).await.expect("frame length");
        let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
        stream.read_exact(&mut frame).await.expect("frame");
        match ah_core::expected_events_client::ExpectedEventResponse::from_ssz_bytes(&frame)
            .expect("an ExpectedEventResponse frame")
        {
            ah_core::expected_events_client::ExpectedEventResponse::TurnContext(value) => {
                return String::from_utf8(value).expect("utf-8 traceparent");
            }
            _ => continue,
        }
    }
}

/// Send command-trace frames as the shim frames them.
async fn send_trace_frames(socket: &Path, requests: &[ah_command_trace_proto::Request]) {
    let mut stream = ah_ipc::connect(socket).await.expect("connect to the command-trace bridge");
    for request in requests {
        let body = request.as_ssz_bytes();
        stream
            .write_all(&u32::try_from(body.len()).expect("frame length").to_le_bytes())
            .await
            .expect("write frame length");
        stream.write_all(&body).await.expect("write frame");
    }
    stream.flush().await.expect("flush");
    // Let the bridge read everything before the connection closes.
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn passthrough_recorder_exports_its_session_turn_and_command_spans_and_hands_off_turns() {
    let mut log = TestLog::new("passthrough-recorder-otel");
    let receiver = OtlpHttpReceiver::start().await;
    let ids = ah_otel::SessionTraceIds::derive("root-pt", "sess-pt");
    let trace = ah_recorder::trace_context::SessionTrace::new(ids.session.clone());
    let _traceparent = EnvRestore("AH_TRACEPARENT", std::env::var_os("AH_TRACEPARENT"));
    std::env::set_var("AH_TRACEPARENT", ids.session.to_traceparent());

    let tmp = tempfile::tempdir().expect("tempdir");
    let info = tmp.path().join("agent-info");
    let release = tmp.path().join("release.fifo");
    let mkfifo = std::process::Command::new("mkfifo").arg(&release).status().expect("run mkfifo");
    assert!(mkfifo.success(), "mkfifo");
    // The agent reports its pid and the sockets it was handed, then waits
    // (a shell builtin read: it starts no command of its own) until the
    // test releases it.
    let script = format!(
        r#"printf '%s\n%s\n%s\n' "$$" "$AH_CMDTRACE_SOCKET" "$AH_RECORDER_IPC_SOCKET" > '{info}.tmp' && mv '{info}.tmp' '{info}'; read _ < '{release}'"#,
        info = info.display(),
        release = release.display(),
    );

    // The capture's side of the notification socket.
    let notify_scope =
        allocate_scoped_recorder_socket("notify-otel-", "events.sock").expect("socket path");
    let mut capture_listener =
        ah_ipc::IpcListener::bind(notify_scope.path()).expect("bind the notification socket");

    let telemetry_emitter = emitter(&receiver);
    let mut args = super::session_metadata_tests::minimal_record_args();
    args.command = shim_injectable_shell().to_string_lossy().into_owned();
    args.args = vec!["-c".to_string(), script];
    args.headless = true;
    args.passthrough = true;
    args.out_file = Some(tmp.path().join("out.ahr"));
    args.notification_socket = Some(notify_scope.path().to_string_lossy().into_owned());
    args.anti_halting = Some(Box::new(ah_agents::LiveAntiHaltingSetup::new(
        ah_command_trace_server::anti_halting::AntiHaltingConfig::default()
            .with_evidence_dir(tmp.path().join("evidence")),
        "sess-pt",
    )));
    args.otel = Some(ah_recorder::telemetry::RecorderOtelSetup {
        emitter: telemetry_emitter.clone(),
        attributes: ah_recorder::telemetry::SessionAttributes {
            session_id: Some("sess-pt".into()),
            role: Some("implementer".into()),
            sandbox_type: Some("none".into()),
            campaign_key: Some("root-pt".into()),
            ..Default::default()
        },
    });
    let recording = tokio::spawn(async move {
        // The recorder is !Send; it runs on a thread of its own.
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(execute_with_passthrough_api(args))
        })
        .await
        .expect("recorder thread")
    });

    // --- The agent is up; the capture attaches ------------------------
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let agent_info = loop {
        if let Ok(text) = std::fs::read_to_string(&info) {
            break text;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the agent never reported"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let mut lines = agent_info.lines();
    let agent_pid: u32 = lines.next().expect("pid").parse().expect("numeric pid");
    let cmdtrace_socket = PathBuf::from(lines.next().expect("command-trace socket"));
    let ipc_socket = PathBuf::from(lines.next().expect("recorder IPC socket"));
    log.record("agent", (&agent_pid, &cmdtrace_socket, &ipc_socket));
    assert!(
        !cmdtrace_socket.as_os_str().is_empty(),
        "the command-trace bridge runs"
    );

    let mut capture = tokio::time::timeout(PATIENCE, capture_listener.accept())
        .await
        .expect("the recorder attaches to the capture")
        .expect("accept the recorder");
    let first = tokio::time::timeout(PATIENCE, read_turn_context(&mut capture))
        .await
        .expect("the current turn is handed off on attach");
    assert_eq!(first, trace.turn(1).to_traceparent());

    // --- A person resumes a parked turn: turn 2 opens and is handed off
    let hooks = ah_recorder::ipc::IpcClient::new(ipc_socket);
    assert!(hooks.notify_activity(true).await.expect("park").is_success());
    assert!(hooks.notify_activity(false).await.expect("resume").is_success());
    let second = tokio::time::timeout(PATIENCE, read_turn_context(&mut capture))
        .await
        .expect("the new turn is handed off");
    assert_eq!(second, trace.turn(2).to_traceparent());

    // --- The agent runs a command in turn 2 ---------------------------
    let execution = ah_command_trace_proto::command_id_for_pid(COMMAND_PID);
    send_trace_frames(
        &cmdtrace_socket,
        &[
            ah_command_trace_proto::Request::CommandStart(ah_command_trace_proto::CommandStart {
                command_id: execution,
                pid: COMMAND_PID,
                ppid: agent_pid,
                cwd: tmp.path().to_string_lossy().as_bytes().to_vec(),
                executable: b"/usr/bin/bash".to_vec(),
                args: vec![
                    b"bash".to_vec(),
                    b"-c".to_vec(),
                    format!("GITHUB_TOKEN={SECRET} gh pr list").into_bytes(),
                ],
                env: vec![],
                start_time_ns: 0,
            }),
            ah_command_trace_proto::Request::CommandEnd(ah_command_trace_proto::CommandEnd {
                command_id: execution,
                exit_code: 0,
                signal: 0,
                end_time_ns: 0,
            }),
        ],
    )
    .await;

    // --- The agent exits; the recorder finishes the session -----------
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(&release, b"\n").expect("release the agent");
    let result = tokio::time::timeout(Duration::from_secs(120), recording)
        .await
        .expect("the recorder exits")
        .expect("recorder task");
    log.record("recorder result", &result);
    result.expect("the passthrough recording succeeds");
    assert!(
        telemetry_emitter.pipeline().flush(Duration::from_secs(20)).await,
        "flush"
    );

    // --- What the collector received ----------------------------------
    let spans = receiver.spans();
    log.record("spans", &spans);
    let named = |name: &str| spans.iter().filter(|s| s.name == name).collect::<Vec<_>>();
    let sessions = named("ah.session");
    assert_eq!(sessions.len(), 1, "{spans:?}");
    let session = sessions[0];
    let turns = named("ah.turn");
    let turn = |index: i64| {
        turns
            .iter()
            .find(|t| span_int_attribute(t, "ah.turn.index") == Some(index))
            .unwrap_or_else(|| panic!("turn {index}: {turns:?}"))
    };
    let commands: Vec<_> = named("ah.command_exec")
        .into_iter()
        .filter(|c| span_int_attribute(c, "process.pid") == Some(i64::from(COMMAND_PID)))
        .collect();
    assert_eq!(commands.len(), 1, "{spans:?}");
    let command = commands[0];

    // One trace, campaign → session → turn → command, under the
    // session context `AH_TRACEPARENT` named.
    let trace_id = ids.session.trace_id.to_bytes().to_vec();
    assert!(spans.iter().all(|s| s.trace_id == trace_id), "{spans:?}");
    assert_eq!(session.span_id, ids.session.span_id.to_bytes().to_vec());
    assert_eq!(
        session.parent_span_id,
        ids.campaign.span_id.to_bytes().to_vec()
    );
    for index in [1, 2] {
        assert_eq!(turn(index).parent_span_id, session.span_id);
        assert_eq!(
            turn(index).span_id,
            trace.turn(index as u64).span_id.to_bytes().to_vec()
        );
    }
    assert_eq!(
        command.parent_span_id,
        turn(2).span_id,
        "the command ran in turn 2"
    );
    assert_eq!(span_int_attribute(command, "process.exit_code"), Some(0));
    assert_eq!(
        span_int_attribute(command, "process.parent_pid"),
        Some(i64::from(agent_pid))
    );
    for span in [session, *turn(1), command] {
        assert_eq!(
            span_string_attribute(span, "ah.session_id"),
            Some("sess-pt")
        );
        assert_eq!(span_string_attribute(span, "ah.role"), Some("implementer"));
    }
    // The command line's token was scrubbed before it was queued.
    let Some(ah_otel::proto::tonic::common::v1::any_value::Value::ArrayValue(argv)) =
        span_attribute(command, ah_otel::shield::ATTR_COMMAND_ARGS)
    else {
        panic!("argv exported as a string array: {command:?}");
    };
    let script = argv.values.get(2).and_then(|v| match &v.value {
        Some(ah_otel::proto::tonic::common::v1::any_value::Value::StringValue(s)) => {
            Some(s.as_str())
        }
        _ => None,
    });
    assert_eq!(script, Some("GITHUB_TOKEN=[REDACTED] gh pr list"));
    let raw = receiver.raw_trace_bodies().concat();
    assert!(!raw.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
}

/// `ah agent record --passthrough -- ah claude …`, as the REST executor
/// starts every session: the recorded command is Agent Harbor's launcher,
/// not the agent (issue 2026-11-10, the recorder takes the launcher for
/// the agent). The launcher's child is first reported as a command-string
/// shell (as a launch wrapper is), then executes the agent it marked with
/// `AH_AGENT_LAUNCHED_BY`; the agent runs a shell. The one
/// `ah.command_exec` span is that shell's: the child taken for a command
/// at first is released once the mark shows it is the agent, although it
/// was the recorded command's direct child and ended.
#[tokio::test(flavor = "multi_thread")]
async fn passthrough_recorder_spans_the_commands_of_the_agent_its_command_launches() {
    // The launch wrapper the recorded command forks; then the agent.
    const LAUNCHED_PID: u32 = 3_999_997;
    let mut log = TestLog::new("passthrough-recorder-launched-agent-commands");
    let receiver = OtlpHttpReceiver::start().await;
    let ids = ah_otel::SessionTraceIds::derive("root-la", "sess-la");
    let _traceparent = EnvRestore("AH_TRACEPARENT", std::env::var_os("AH_TRACEPARENT"));
    std::env::set_var("AH_TRACEPARENT", ids.session.to_traceparent());

    let tmp = tempfile::tempdir().expect("tempdir");
    let info = tmp.path().join("launcher-info");
    let release = tmp.path().join("release.fifo");
    let mkfifo = std::process::Command::new("mkfifo").arg(&release).status().expect("run mkfifo");
    assert!(mkfifo.success(), "mkfifo");
    // The recorded launcher reports its pid and the command-trace socket,
    // then waits until the test releases it.
    let script = format!(
        r#"printf '%s\n%s\n' "$$" "$AH_CMDTRACE_SOCKET" > '{info}.tmp' && mv '{info}.tmp' '{info}'; read _ < '{release}'"#,
        info = info.display(),
        release = release.display(),
    );

    let telemetry_emitter = emitter(&receiver);
    let mut args = super::session_metadata_tests::minimal_record_args();
    args.command = shim_injectable_shell().to_string_lossy().into_owned();
    args.args = vec!["-c".to_string(), script];
    args.headless = true;
    args.passthrough = true;
    args.out_file = Some(tmp.path().join("out.ahr"));
    args.anti_halting = Some(Box::new(ah_agents::LiveAntiHaltingSetup::new(
        ah_command_trace_server::anti_halting::AntiHaltingConfig::default()
            .with_evidence_dir(tmp.path().join("evidence")),
        "sess-la",
    )));
    args.otel = Some(ah_recorder::telemetry::RecorderOtelSetup {
        emitter: telemetry_emitter.clone(),
        attributes: ah_recorder::telemetry::SessionAttributes {
            session_id: Some("sess-la".into()),
            ..Default::default()
        },
    });
    let recording = tokio::spawn(async move {
        // The recorder is !Send; it runs on a thread of its own.
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(execute_with_passthrough_api(args))
        })
        .await
        .expect("recorder thread")
    });

    let deadline = tokio::time::Instant::now() + PATIENCE;
    let launcher_info = loop {
        if let Ok(text) = std::fs::read_to_string(&info) {
            break text;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the launcher never reported"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let mut lines = launcher_info.lines();
    let launcher_pid: u32 = lines.next().expect("pid").parse().expect("numeric pid");
    let cmdtrace_socket = PathBuf::from(lines.next().expect("command-trace socket"));
    log.record("launcher", (&launcher_pid, &cmdtrace_socket));
    assert!(
        !cmdtrace_socket.as_os_str().is_empty(),
        "the command-trace bridge runs"
    );

    let start = |pid: u32, ppid: u32, argv: &[&str], env: Vec<Vec<u8>>| {
        ah_command_trace_proto::Request::CommandStart(ah_command_trace_proto::CommandStart {
            command_id: ah_command_trace_proto::command_id_for_pid(pid),
            pid,
            ppid,
            cwd: tmp.path().to_string_lossy().as_bytes().to_vec(),
            executable: argv[0].as_bytes().to_vec(),
            args: argv.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
            env,
            start_time_ns: 0,
        })
    };
    let end = |pid: u32| {
        ah_command_trace_proto::Request::CommandEnd(ah_command_trace_proto::CommandEnd {
            command_id: ah_command_trace_proto::command_id_for_pid(pid),
            exit_code: 0,
            signal: 0,
            end_time_ns: 0,
        })
    };
    let marker = format!(
        "{}={launcher_pid}",
        ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV
    )
    .into_bytes();
    send_trace_frames(
        &cmdtrace_socket,
        &[
            // The launch wrapper, reported with its command string.
            start(
                LAUNCHED_PID,
                launcher_pid,
                &["/bin/sh", "-c", "exec claude -p go"],
                vec![],
            ),
            // It executes the agent, marked by the launcher.
            start(
                LAUNCHED_PID,
                launcher_pid,
                &["/usr/local/bin/claude", "-p", "go"],
                vec![marker],
            ),
            start(
                COMMAND_PID,
                LAUNCHED_PID,
                &["/usr/bin/bash", "-c", "echo hi > file"],
                vec![],
            ),
            end(COMMAND_PID),
            end(LAUNCHED_PID),
        ],
    )
    .await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(&release, b"\n").expect("release the launcher");
    let result = tokio::time::timeout(Duration::from_secs(120), recording)
        .await
        .expect("the recorder exits")
        .expect("recorder task");
    log.record("recorder result", &result);
    result.expect("the passthrough recording succeeds");
    assert!(
        telemetry_emitter.pipeline().flush(Duration::from_secs(20)).await,
        "flush"
    );

    let spans = receiver.spans();
    log.record("spans", &spans);
    let commands: Vec<(Option<i64>, Option<i64>)> = spans
        .iter()
        .filter(|span| span.name == "ah.command_exec")
        .map(|span| {
            (
                span_int_attribute(span, "process.pid"),
                span_int_attribute(span, "process.parent_pid"),
            )
        })
        .collect();
    assert_eq!(
        commands,
        [(Some(i64::from(COMMAND_PID)), Some(i64::from(LAUNCHED_PID)))],
        "only the agent's shell is a command: {spans:?}"
    );
}
