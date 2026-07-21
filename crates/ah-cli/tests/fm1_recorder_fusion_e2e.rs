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

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
    child.wait_with_output().expect("collect output")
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
    std::fs::copy(&sample_src, &staged).expect("stage sample");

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
        .env("CODEX_HOME", &codex_home);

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
    std::fs::copy(&sample_src, &staged).expect("stage sample");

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
        .env("CODEX_HOME", &codex_home);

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
