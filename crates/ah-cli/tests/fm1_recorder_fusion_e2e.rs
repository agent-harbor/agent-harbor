// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FM1 end-to-end: `ah agent record` feeds the agent's native session-file
//! events into its EventFusionBuffer, so the recording's AHR carries fused
//! tool_use / tool_result / thought `RecAgentEvent`s (not just SESSION_INFO).
//!
//! This drives the REAL `ah agent record` subprocess against a deterministic
//! mock agent (a `sh -c` child that drops a real codex rollout JSONL into its
//! native `$CODEX_HOME` and prints a couple of lines) — no real LLM, no real
//! third-party agent binary, no daemon (no `--task-manager-socket`). The
//! recorder discovers the native session file, runs the real
//! `CodexSessionWatcher`, and routes each parsed SessionEvent through the fusion
//! buffer into the AHR.

use ah_process_output::ReliableWaitWithOutput;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[path = "common/user_profile.rs"]
mod user_profile;

use ah_recorder::{AhrEvent, AhrReader};
use ah_rest_api_contract::types::SessionEvent;

/// Wait up to `timeout` for the child to exit; kill it if it overruns. Returns
/// the collected output.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> std::process::Output {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `ah agent record`");

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_status) => break,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    child.reliable_wait_with_output().expect("collect output")
}

fn claude_user_message(cwd: &std::path::Path, content: &str) -> String {
    serde_json::json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": cwd,
        "sessionId": uuid::Uuid::new_v4().to_string(),
        "version": "test",
        "type": "user",
        "message": { "role": "user", "content": content },
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339(),
    })
    .to_string()
        + "\n"
}

fn stage_current_codex_fixture(
    source: &std::path::Path,
    destination: &std::path::Path,
    cwd: &std::path::Path,
) {
    let contents = std::fs::read_to_string(source).expect("read Codex rollout fixture");
    let mut lines = contents.lines();
    let mut metadata: serde_json::Value =
        serde_json::from_str(lines.next().expect("Codex fixture metadata line"))
            .expect("parse Codex fixture metadata");
    metadata["timestamp"] =
        serde_json::json!((chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339());
    metadata["payload"]["meta"]["cwd"] = serde_json::json!(cwd);
    let mut staged = serde_json::to_string(&metadata).expect("serialize current Codex metadata");
    staged.push('\n');
    for line in lines {
        staged.push_str(line);
        staged.push('\n');
    }
    std::fs::write(destination, staged).expect("stage current Codex rollout fixture");
}

#[test]
fn e2e_recorded_session_ahr_carries_fused_tool_events() {
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let tmp = tempfile::tempdir().expect("tempdir");
    let workdir = tmp.path().join("work");
    std::fs::create_dir_all(&workdir).expect("mkdir work");
    let codex_home = tmp.path().join("codex-home");
    std::fs::create_dir_all(codex_home.join("sessions")).expect("mkdir codex sessions");

    // Stage the real codex rollout sample the deterministic child drops into its
    // native session directory during the recorded turn.
    let sample_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl");
    assert!(
        sample_src.exists(),
        "codex rollout sample missing: {}",
        sample_src.display()
    );
    let staged = tmp.path().join("codex.rollout.jsonl");
    stage_current_codex_fixture(&sample_src, &staged, &workdir);

    let ahr_path = tmp.path().join("recording.ahr");
    let session_dst = codex_home.join("sessions").join("rollout-2026-07-15T00-00-00-fm1.jsonl");

    // Deterministic "agent": print some terminal output, drop the native rollout
    // file mid-turn, print more output, then exit.
    let script = format!(
        "printf 'starting echo turn\\n'; sleep 0.3; cp '{src}' '{dst}'; \
         printf 'wrote terminal-output.txt\\n'; sleep 0.8",
        src = staged.display(),
        dst = session_dst.display(),
    );

    let mut cmd = Command::new(ah_bin);
    cmd.arg("agent")
        .arg("record")
        .arg("--agent-software")
        .arg("codex")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--headless")
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--env")
        .arg(format!("CODEX_HOME={}", codex_home.display()))
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(&script)
        .current_dir(&workdir)
        // Also set CODEX_HOME on the recorder process so its watcher-root
        // discovery resolves the codex native session dir even if `--env` is not
        // reflected back into the recorder's own environment.
        .env("CODEX_HOME", &codex_home)
        // The recorder's own state root: it lists the native session it pins
        // in `$AH_HOME/recorded-native-sessions.jsonl`, which must never be
        // the real user's.
        .envs(user_profile::user_profile_env(&tmp.path().join("profile")))
        .env("AH_HOME", tmp.path().join("ah-home"));

    let output = run_with_timeout(cmd, Duration::from_secs(60));

    assert!(
        ahr_path.exists(),
        "`ah agent record` did not produce an AHR at {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        ahr_path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let mut reader = AhrReader::new(&ahr_path).expect("open AHR");
    let events = reader.read_all_events().expect("read AHR events");

    let mut tool_uses = 0usize;
    let mut tool_results = 0usize;
    let mut thoughts = 0usize;
    for e in &events {
        if let AhrEvent::AgentEvent { payload, .. } = e {
            match serde_json::from_slice::<SessionEvent>(payload) {
                Ok(SessionEvent::ToolUse(_)) => tool_uses += 1,
                Ok(SessionEvent::ToolResult(_)) => tool_results += 1,
                Ok(SessionEvent::Thought(_)) => thoughts += 1,
                _ => {}
            }
        }
    }

    assert!(
        tool_uses >= 1 && tool_results >= 1 && thoughts >= 1,
        "recording's AHR must surface fused tool_use/tool_result/thought RecAgentEvents \
         (tool_use={tool_uses}, tool_result={tool_results}, thought={thoughts}); \
         total_events={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        events.len(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// A1 (FM1 passthrough carve-out): the SAME fusion enrichment must hold on the
/// headless PASSTHROUGH launch path — `ah agent record --passthrough --headless`
/// routes (main.rs) into `execute_with_passthrough_api` / `PassthroughRecorder`,
/// which now spawns the per-agent native session-file watcher and feeds each
/// parsed event into the recorder's own EventFusionBuffer over the
/// `SessionEventFeed` channel. Driven against the same deterministic mock agent
/// (a `sh -c` child that drops a real codex rollout JSONL into its native
/// `$CODEX_HOME` mid-turn) — no real LLM, no daemon socket.
#[test]
fn e2e_passthrough_recorded_session_ahr_carries_fused_tool_events() {
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let tmp = tempfile::tempdir().expect("tempdir");
    let workdir = tmp.path().join("work");
    std::fs::create_dir_all(&workdir).expect("mkdir work");
    let codex_home = tmp.path().join("codex-home");
    std::fs::create_dir_all(codex_home.join("sessions")).expect("mkdir codex sessions");

    let sample_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl");
    assert!(
        sample_src.exists(),
        "codex rollout sample missing: {}",
        sample_src.display()
    );
    let staged = tmp.path().join("codex.rollout.jsonl");
    stage_current_codex_fixture(&sample_src, &staged, &workdir);

    let ahr_path = tmp.path().join("recording.ahr");
    let session_dst = codex_home.join("sessions").join("rollout-2026-07-15T00-00-00-a1pt.jsonl");

    // Deterministic "agent": print output, drop the native rollout file
    // mid-turn, print more output, then exit. The extra tail sleep keeps the
    // passthrough recorder's spawned event loop live long enough for the
    // watcher to discover + forward the parsed events before the child exits
    // (the post-loop drain catches any straggler either way).
    let script = format!(
        "printf 'starting echo turn\\n'; sleep 0.3; cp '{src}' '{dst}'; \
         printf 'wrote terminal-output.txt\\n'; sleep 1.0",
        src = staged.display(),
        dst = session_dst.display(),
    );

    let mut cmd = Command::new(ah_bin);
    cmd.arg("agent")
        .arg("record")
        .arg("--agent-software")
        .arg("codex")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--passthrough")
        .arg("--headless")
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--env")
        .arg(format!("CODEX_HOME={}", codex_home.display()))
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(&script)
        .current_dir(&workdir)
        // Also set CODEX_HOME on the recorder process so its watcher-root
        // discovery resolves the codex native session dir even if `--env` is not
        // reflected back into the recorder's own environment.
        .env("CODEX_HOME", &codex_home)
        // The recorder's own state root: it lists the native session it pins
        // in `$AH_HOME/recorded-native-sessions.jsonl`, which must never be
        // the real user's.
        .envs(user_profile::user_profile_env(&tmp.path().join("profile")))
        .env("AH_HOME", tmp.path().join("ah-home"));

    let output = run_with_timeout(cmd, Duration::from_secs(60));

    assert!(
        ahr_path.exists(),
        "`ah agent record --passthrough` did not produce an AHR at {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        ahr_path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let mut reader = AhrReader::new(&ahr_path).expect("open AHR");
    let events = reader.read_all_events().expect("read AHR events");

    let mut tool_uses = 0usize;
    let mut tool_results = 0usize;
    let mut thoughts = 0usize;
    for e in &events {
        if let AhrEvent::AgentEvent { payload, .. } = e {
            match serde_json::from_slice::<SessionEvent>(payload) {
                Ok(SessionEvent::ToolUse(_)) => tool_uses += 1,
                Ok(SessionEvent::ToolResult(_)) => tool_results += 1,
                Ok(SessionEvent::Thought(_)) => thoughts += 1,
                _ => {}
            }
        }
    }

    assert!(
        tool_uses >= 1 && tool_results >= 1 && thoughts >= 1,
        "passthrough recording's AHR must surface fused tool_use/tool_result/thought RecAgentEvents \
         (tool_use={tool_uses}, tool_result={tool_results}, thought={thoughts}); \
         total_events={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        events.len(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn e2e_local_claude_recording_excludes_ambient_same_workspace_session() {
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let tmp = tempfile::tempdir().expect("tempdir");
    let target_workspace = tmp.path().join("target-workspace");
    std::fs::create_dir_all(&target_workspace).expect("create target workspace");
    let ah_home = tmp.path().join("ah-home");
    let ambient_claude_config = tmp.path().join("ambient-claude-config");
    let target_project = ah_home.join("agents/claude/.claude/projects/target");
    let foreign_project = ambient_claude_config.join("projects/foreign");
    std::fs::create_dir_all(&target_project).expect("create target Claude project");
    std::fs::create_dir_all(&foreign_project).expect("create foreign Claude project");

    let staged_target = tmp.path().join("target.jsonl");
    let staged_foreign = tmp.path().join("foreign.jsonl");
    let staged_foreign_append = tmp.path().join("foreign-append.jsonl");
    std::fs::write(
        &staged_target,
        claude_user_message(&target_workspace, "TARGET_NATIVE_PAYLOAD"),
    )
    .expect("stage target Claude payload");
    std::fs::write(
        &staged_foreign,
        claude_user_message(&target_workspace, "FOREIGN_NATIVE_INITIAL"),
    )
    .expect("stage foreign Claude payload");
    std::fs::write(
        &staged_foreign_append,
        claude_user_message(&target_workspace, "FOREIGN_NATIVE_MUTATED"),
    )
    .expect("stage foreign Claude append");

    let target_session = target_project.join("target-session.jsonl");
    let foreign_session = foreign_project.join("foreign-session.jsonl");
    let script = format!(
        "cp '{target_src}' '{target_dst}'; cp '{foreign_src}' '{foreign_dst}'; \
         sleep 0.3; cat '{foreign_append}' >> '{foreign_dst}'; sleep 1.0",
        target_src = staged_target.display(),
        target_dst = target_session.display(),
        foreign_src = staged_foreign.display(),
        foreign_dst = foreign_session.display(),
        foreign_append = staged_foreign_append.display(),
    );
    let ahr_path = tmp.path().join("local-claude-isolation.ahr");
    let mut command = Command::new(ah_bin);
    command
        .arg("agent")
        .arg("record")
        .arg("--agent-software")
        .arg("claude")
        .arg("--repo")
        .arg(&target_workspace)
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--passthrough")
        .arg("--headless")
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--env")
        .arg(format!("AH_HOME={}", ah_home.display()))
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(script)
        .current_dir(&target_workspace)
        // This is deliberately process ambient rather than a `--env` child
        // override. Discovery must stay in AH_HOME even though the shell child
        // inherits this unrelated native-agent home.
        .env("CLAUDE_CONFIG_DIR", &ambient_claude_config)
        // The recorder's own state root too: it lists the native session it
        // pins in `$AH_HOME/recorded-native-sessions.jsonl`, which must never
        // be the real user's.
        .envs(user_profile::user_profile_env(&tmp.path().join("profile")))
        .env("AH_HOME", &ah_home);
    let output = run_with_timeout(command, Duration::from_secs(60));

    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/fm1-recorder-fusion-e2e");
    std::fs::create_dir_all(&log_dir).expect("create test log directory");
    let log_path = log_dir.join(format!(
        "local-claude-isolation-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(
        &log_path,
        format!(
            "status={}\nstdout={}\nstderr={}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .expect("write test log");
    let failure_hint = || {
        let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };
    assert!(
        output.status.success(),
        "local recorder failed; {}",
        failure_hint()
    );

    let mut reader = AhrReader::new(&ahr_path).expect("open local isolation AHR");
    let events = reader.read_all_events().expect("read local isolation AHR");
    let payloads = events
        .iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => Some(String::from_utf8_lossy(payload)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        payloads.contains("TARGET_NATIVE_PAYLOAD"),
        "target Claude payload was not fused into its AHR; {}",
        failure_hint()
    );
    assert!(
        !payloads.contains("FOREIGN_NATIVE"),
        "foreign Claude payload leaked into target AHR; {}",
        failure_hint()
    );
}

/// A remote-command recorder receives semantic native events from the guest.
/// Even a host Claude file that changes after the remote spawn handshake and
/// otherwise matches the target workspace must never be opened or fused into
/// the host AHR. Host-owned orchestration metadata remains present.
#[test]
fn e2e_remote_command_never_consumes_changed_host_native_session() {
    use std::io::Write as _;

    use ah_core::task_manager_wire::TaskManagerMessage;
    use ah_recorder::{SpawnAck, SpawnRequest};

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let tmp = tempfile::tempdir().expect("tempdir");
    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/fm1-recorder-fusion-e2e");
    std::fs::create_dir_all(&log_dir).expect("create test log directory");
    let log_path = log_dir.join(format!(
        "remote-host-isolation-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));

    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create target workspace");
    let claude_config = tmp.path().join("claude-config");
    let host_project = claude_config.join("projects/target");
    std::fs::create_dir_all(&host_project).expect("create host Claude project directory");
    let host_session = host_project.join("host-session.jsonl");
    std::fs::write(
        &host_session,
        claude_user_message(&workspace, "HOST_PREEXISTING_PAYLOAD"),
    )
    .expect("seed host Claude session");
    let watcher_env = vec![(
        "CLAUDE_CONFIG_DIR".to_string(),
        claude_config.display().to_string(),
    )];
    let _host_discovery_blocker = ah_agents::prepare_recorder_session_watcher(
        &ah_core::observed_events::AgentType::ClaudeCode,
        &watcher_env,
        &workspace,
    )
    .expect("hold host native-discovery ownership lease");

    let socket_path = tmp.path().join("remote-command.sock");
    let socket_path_for_server = socket_path.clone();
    let host_session_for_server = host_session.clone();
    let workspace_for_server = workspace.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let server = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build mock remote runtime");
        runtime.block_on(async move {
            let mut listener = ah_ipc::IpcListener::bind(&socket_path_for_server)
                .expect("bind mock command server");
            ready_tx.send(()).expect("signal mock command readiness");
            let mut stream = tokio::time::timeout(Duration::from_secs(20), listener.accept())
                .await
                .expect("remote recorder did not connect")
                .expect("accept remote recorder");
            let request =
                SpawnRequest::read_from(&mut stream).await.expect("read remote spawn request");
            SpawnAck::ok(4242).write_to(&mut stream).await.expect("write remote spawn ack");

            let mut host_file = std::fs::OpenOptions::new()
                .append(true)
                .open(&host_session_for_server)
                .expect("open host native session for append");
            host_file
                .write_all(
                    claude_user_message(&workspace_for_server, "HOST_NATIVE_SHOULD_NOT_APPEAR")
                        .as_bytes(),
                )
                .expect("append host native payload after remote launch");
            host_file.sync_all().expect("sync host native payload");

            TaskManagerMessage::PtyData(b"remote-command-output\n".to_vec())
                .write_to(&mut stream)
                .await
                .expect("write remote PTY data");
            tokio::time::sleep(Duration::from_millis(500)).await;
            TaskManagerMessage::PtyExit(0)
                .write_to(&mut stream)
                .await
                .expect("write remote PTY exit");
            request
        })
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("mock command server did not become ready");

    let ahr_path = tmp.path().join("remote-recording.ahr");
    let mut command = Command::new(ah_bin);
    command
        .arg("agent")
        .arg("record")
        .arg("--agent-software")
        .arg("claude")
        .arg("--session-id")
        .arg("remote-host-isolation")
        .arg("--repo")
        .arg(&workspace)
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--passthrough")
        .arg("--headless")
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--env")
        .arg(format!("CLAUDE_CONFIG_DIR={}", claude_config.display()))
        .arg("--")
        .arg("host-command-must-not-run")
        .current_dir(&workspace)
        .env("CLAUDE_CONFIG_DIR", &claude_config)
        .env("AH_REMOTE_COMMAND_EXEC_SOCKET", &socket_path)
        // Never the real user's state root (the ledger of recorded native
        // sessions lives there).
        .envs(user_profile::user_profile_env(&tmp.path().join("profile")))
        .env("AH_HOME", tmp.path().join("ah-home"));

    let output = run_with_timeout(command, Duration::from_secs(60));
    let request = server.join().expect("mock remote server panicked");
    std::fs::write(
        &log_path,
        format!(
            "status={}\nrequest={request:?}\nstdout={}\nstderr={}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .expect("write test log");
    let failure_hint = || {
        let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };
    assert!(
        output.status.success(),
        "remote recorder failed; {}",
        failure_hint()
    );

    let mut reader = AhrReader::new(&ahr_path).expect("open remote AHR");
    let events = reader.read_all_events().expect("read remote AHR");
    let mut saw_session_metadata = false;
    let mut saw_monitoring_capabilities = false;
    for event in &events {
        let AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        assert!(
            !String::from_utf8_lossy(payload).contains("HOST_NATIVE_SHOULD_NOT_APPEAR"),
            "changed host native payload leaked into remote AHR; {}",
            failure_hint()
        );
        if let Ok(SessionEvent::Orchestration(orchestration)) =
            serde_json::from_slice::<SessionEvent>(payload)
        {
            saw_session_metadata |= orchestration.kind == b"session_metadata";
            saw_monitoring_capabilities |= orchestration.kind == b"monitoring_capabilities";
        }
    }
    assert!(
        saw_session_metadata && saw_monitoring_capabilities,
        "remote AHR lost host orchestration metadata; {}",
        failure_hint()
    );
}
