// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! The live recorder's lineage total, end to end (`specs/LLM-Request-Capture.md`
//! LRC-AREQ2): a recorded launch (`ah agent record`, its live viewer in a
//! pseudo-terminal) whose agent reports its own session through Claude Code's
//! status-line command (`ah agent status-line`, the input Claude Code gives it
//! on stdin) finds the earlier session of the same conversation in the local
//! daemon's database and shows its cost as the lineage.
//!
//! Layer: the real `ah` binary, the real recorder event loop and live view,
//! the real status-line command reaching the recorder's real IPC socket
//! (`AH_RECORDER_IPC_SOCKET`, which the recorder gives its agent), the real
//! resolver against a real migrated daemon database at `AH_DAEMON_DB_PATH`
//! holding the earlier session as the daemon stores it. The stand-ins: the
//! agent is a shell script that does what Claude Code's status line does
//! (runs the configured command with the status-line JSON), and the terminal
//! is a pseudo-terminal this test owns. What the live view resolved is read
//! from the recorder's log ("live view resolved a lineage",
//! `ah_tui::record::LIVE_USAGE_LOG_TARGET`), logged where the view model takes
//! the lineage.
//!
//! The Codex case (`a_recorded_codex_resume_reports_its_thread`) runs the
//! real `ah agent record --headless` in both recorder loops with a script
//! standing in for Codex that writes a rollout where Codex writes one, and
//! reads what the recorder recorded from its `.ahr`: Codex reports no session
//! through a status line, so its thread reaches the recording only through
//! the recorder's watcher of its rollout files. The OpenCode case
//! (`a_recorded_opencode_session_reports_its_id`) does the same with a script
//! standing in for OpenCode and OpenCode's JSON store. In both, the session's
//! file and its earlier entries exist before the launch, as they do when a
//! user continues a session, and the script only appends the new turn: Codex
//! appends to the existing rollout on `codex resume`
//! (`RolloutRecorderParams::Resume`, `third-party/codex/codex-rs/rollout/src/
//! recorder.rs`), and OpenCode adds the turn's message to the existing
//! session and rewrites its session file. The recorder follows that
//! pre-existing session only because the launch's own arguments continue it
//! (`specs/AHR-Event-Fusion.md` § Native Session Ownership Invariant, rule
//! 4's exception, approved 2026-11-11): the ones that name it
//! (`codex resume <uuid>`, `opencode --session <id>`) report its id from the
//! arguments, and for those that continue "the most recent session"
//! (`codex resume --last`, `opencode --continue`; the
//! `..._reports_the_thread_it_continues` / `..._the_session_it_continues`
//! cases) the recorder names the session the agent picks before spawn, with
//! a more recent session the agent does not pick beside it, and reports it
//! from its header once the agent writes to it. Every case checks that the
//! recording holds the new turn and none of the session's history.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    SessionAgentSessionReportEvent, SessionEvent, SessionLlmUsageEvent, TokenUsage,
};

const DEADLINE: Duration = Duration::from_secs(120);

fn earlier_session_events() -> Vec<SessionEvent> {
    let mut events = vec![SessionEvent::AgentSessionReport(
        SessionAgentSessionReportEvent {
            agent: b"claude".to_vec(),
            native_session_id: b"conversation-1".to_vec(),
            total_cost_micro_usd: Some(400_000),
            resumed: false,
            timestamp: 1_794_300_000_000,
            source: b"status-line".to_vec(),
        },
    )];
    for (index, input) in [300_000u64, 100_000].into_iter().enumerate() {
        events.push(SessionEvent::LlmUsage(SessionLlmUsageEvent {
            request_id: format!("earlier-{index}").into_bytes(),
            role: b"main".to_vec(),
            model: b"claude-opus-5-5".to_vec(),
            usage: Some(Arc::new(TokenUsage {
                input_tokens: Some(input),
                output_tokens: Some(0),
                ..TokenUsage::default()
            })),
            source: b"local-proxy".to_vec(),
            started_at_ms: 1_794_300_000_000,
            completed_at_ms: 1_794_300_001_000,
            timestamp: 1_794_300_001,
            ..Default::default()
        }));
    }
    events
}

/// Claude Opus 5.5's input rate, read from the price table as plain TOML.
fn opus_input_rate() -> f64 {
    let document: toml::Value =
        toml::from_str(include_str!("../../ah-llm-cost/data/price-table.toml")).expect("table");
    document["provider"]
        .as_array()
        .expect("providers")
        .iter()
        .flat_map(|provider| provider["model"].as_array().into_iter().flatten())
        .find(|row| row["id"].as_str() == Some("claude-opus-5-5"))
        .and_then(|row| row["input"].as_float())
        .expect("the row's input rate")
}

/// The "live view resolved a lineage" lines of `log`: (sessions, USD).
fn resolved(log: &Path) -> Vec<(u32, f64)> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .filter(|line| line.contains("live view resolved a lineage"))
        .filter_map(|line| {
            // The log may be coloured: drop `ESC [ … letter` sequences.
            let mut plain = String::with_capacity(line.len());
            let mut chars = line.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\u{1b}' && chars.peek() == Some(&'[') {
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() {
                            break;
                        }
                    }
                    continue;
                }
                plain.push(c);
            }
            let line = plain.as_str();
            let field = |name: &str| {
                line.split_whitespace()
                    .find_map(|token| token.strip_prefix(&format!("{name}=")))
                    .map(|value| value.trim_matches('"').trim_end_matches(',').to_string())
            };
            Some((
                field("sessions")?.parse().ok()?,
                field("api_equivalent_usd")?.parse().ok()?,
            ))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_recorder_resolves_the_lineage_of_a_status_line_report() {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read as _, Write as _};

    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("daemon.sqlite");
    let database = ah_local_db::Database::open_sqlite_path(&db, &Default::default())
        .await
        .expect("migrate the daemon database");
    let store = ah_local_db::session_events::SessionEventStore::new(database.pool());
    for event in earlier_session_events() {
        let (kind, payload) = ah_rest_api_contract::durable_session_event(&event).expect("json");
        store.append("session-earlier", &kind, Some(&payload)).await.expect("append");
    }
    drop(database);

    let ah = Path::new(env!("CARGO_BIN_EXE_ah"));
    let release = dir.path().join("release");
    let log = dir.path().join("recorder.log");
    let agent = dir.path().join("agent.sh");
    // What Claude Code does on a status-line update: run the configured
    // command with its session's state as JSON on stdin (the session it
    // resumed keeps its id).
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\nprintf '%s' '{{\"session_id\":\"conversation-1\",\"cost\":{{\"total_cost_usd\":0.5}}}}' | '{ah}' agent status-line\necho reported\nwhile [ ! -f '{release}' ]; do sleep 0.2; done\n",
            ah = ah.display(),
            release = release.display()
        ),
    )
    .expect("write the agent");

    let mut builder = CommandBuilder::new(ah);
    builder.args([
        "agent",
        "record",
        "--session-id",
        "session-now",
        "--out-file",
        &dir.path().join("now.ahr").display().to_string(),
        "/bin/sh",
        &agent.display().to_string(),
    ]);
    for name in [
        "AH_RECORDER_IPC_SOCKET",
        "AH_SESSION_ID",
        "AH_DAEMON_SOCKET",
        "LD_PRELOAD",
    ] {
        builder.env_remove(name);
    }
    builder.env("AH_HOME", dir.path().join("ah-home"));
    builder.env("AH_DAEMON_DB_PATH", &db);
    builder.env("AH_LOG_FILE", &log);
    builder.env("RUST_LOG", "info");
    builder.env("TERM", "xterm-256color");
    builder.cwd(dir.path());
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open a terminal");
    let mut child = pair.slave.spawn_command(builder).expect("spawn the recorder");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("reader");
    let mut replies = pair.master.take_writer().expect("writer");
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&buf[..n]);
            for _ in 0..text.matches("\x1b[6n").count() {
                let _ = replies.write_all(b"\x1b[1;1R");
            }
            for _ in 0..(text.matches("\x1b[c").count() + text.matches("\x1b[0c").count()) {
                let _ = replies.write_all(b"\x1b[?62;22c");
            }
            let _ = replies.flush();
        }
    });

    let started = Instant::now();
    let lines = loop {
        let lines = resolved(&log);
        if !lines.is_empty() || started.elapsed() > DEADLINE {
            break lines;
        }
        if let Ok(Some(status)) = child.try_wait() {
            panic!(
                "the recorder exited early ({status:?}); log {}",
                log.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    std::fs::write(&release, b"go").expect("release the agent");
    let wait = Instant::now();
    while child.try_wait().ok().flatten().is_none() && wait.elapsed() < Duration::from_secs(30) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = child.kill();
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let (sessions, usd) = *lines.first().unwrap_or_else(|| {
        panic!(
            "the live view resolved no lineage; recorder log:\n{}",
            text.lines().rev().take(80).collect::<Vec<_>>().join("\n")
        )
    });
    assert_eq!(sessions, 1);
    let expected = 0.4 * opus_input_rate();
    assert!((usd - expected).abs() < 1e-9, "{usd} != {expected}");
}

/// A Codex rollout as Codex 0.130 writes it: the first line a `session_meta`
/// whose payload is `SessionMetaLine` (`third-party/codex/codex-rs/protocol/
/// src/protocol.rs`: `SessionMeta` flattened beside `git`, its `id` the
/// thread `codex resume <id>` keeps, its `source` the kind of session), then
/// the conversation lines of the recorder's Codex fixture
/// (`ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl`, whose user turn is
/// [`CODEX_HISTORY`]). Stamped a day ago and in `cwd`: the earlier launch's
/// rollout, which the resumed launch continues.
fn codex_rollout(thread: &str, cwd: &Path, source: &str) -> String {
    let header = serde_json::json!({
        "timestamp": (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339(),
        "type": "session_meta",
        "payload": {
            "session_id": thread,
            "id": thread,
            "timestamp": (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339(),
            "cwd": cwd,
            "originator": "codex_cli_rs",
            "cli_version": "0.130.0",
            "source": source,
        },
    });
    let fixture = include_str!("../../ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl");
    let body = fixture.lines().skip(1).collect::<Vec<_>>().join("\n");
    format!("{header}\n{body}\n")
}

/// The user turn of the Codex fixture's history.
const CODEX_HISTORY: &str = "Run echo command to print hello";

/// The turn every resumed agent adds, as its text.
const NEW_TURN: &str = "M5B-NEW-TURN";

/// The agent's session reports a recording holds.
fn recorded_reports(recording: &Path) -> Vec<ah_domain_types::AgentSessionReport> {
    let events = ah_recorder::AhrReader::new(recording)
        .and_then(|mut reader| reader.read_all_events())
        .unwrap_or_else(|error| panic!("read {}: {error}", recording.display()));
    ah_tui::view_model::recorded_usage_events(&events)
        .into_iter()
        .filter_map(|event| match event {
            ah_core::SessionEvent::AgentSessionReport { report, .. } => Some(report),
            _ => None,
        })
        .collect()
}

/// The payloads of the agent events a recording holds (what the recorder's
/// watcher forwarded from the agent's native session), joined.
fn recorded_agent_events(recording: &Path) -> String {
    let events = ah_recorder::AhrReader::new(recording)
        .and_then(|mut reader| reader.read_all_events())
        .unwrap_or_else(|error| panic!("read {}: {error}", recording.display()));
    events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                Some(String::from_utf8_lossy(payload).into_owned())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Run `ah agent record --headless` (with `--passthrough` for the
/// passthrough recorder's loop) as `agent_software`, recording `agent` with
/// `args` in `work` into `out`, with `env` given to the agent and the
/// recorder. Returns the diagnostics a failed assertion prints; the
/// recorder's success is asserted here.
async fn record_headless(
    agent_software: &str,
    passthrough: bool,
    (agent, args): (&Path, &[&str]),
    env: (&str, &Path),
    (work, ah_home, out): (&Path, &Path, &Path),
) -> String {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command.args([
        "agent",
        "record",
        "--agent-software",
        agent_software,
        "--headless",
    ]);
    if passthrough {
        command.arg("--passthrough");
    }
    command
        .args([
            "--session-id",
            &format!("session-{agent_software}-now"),
            "--out-file",
        ])
        .arg(out)
        .arg("--env")
        .arg(format!("{}={}", env.0, env.1.display()))
        .arg("--")
        .arg(agent)
        .args(args);
    for name in [
        "AH_RECORDER_IPC_SOCKET",
        "AH_SESSION_ID",
        "AH_DAEMON_SOCKET",
        "LD_PRELOAD",
    ] {
        command.env_remove(name);
    }
    let output = tokio::time::timeout(
        DEADLINE,
        command
            .env("AH_HOME", ah_home)
            .env(env.0, env.1)
            .current_dir(work)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("the recorder finishes")
    .expect("run the recorder");
    let diagnostics = format!(
        "passthrough={passthrough} args={args:?} status={}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .rev()
            .take(60)
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(output.status.success(), "{diagnostics}");
    diagnostics
}

/// Write `script` as the executable `name` in `dir`.
fn agent_script(dir: &Path, name: &str, script: &str) -> std::path::PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let path = bin.join(name);
    std::fs::write(&path, script).expect("write the agent");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make the agent executable");
    path
}

/// Assert that the resolver finds, for the reports a recording of
/// `agent`'s session `native_id` holds, the earlier Agent Harbor session that
/// reported the same id (written to a fresh daemon database in `dir` as the
/// daemon stores it), and that the lineage total is that session's cost.
async fn assert_lineage_covers_the_earlier_session(
    dir: &Path,
    agent: &str,
    native_id: &str,
    reports: &[ah_domain_types::AgentSessionReport],
) {
    let resumed = reports
        .iter()
        .find(|report| report.native_session_id == native_id)
        .unwrap_or_else(|| panic!("no report of {native_id}: {reports:?}"))
        .resumed;
    let db = dir.join("daemon.sqlite");
    let database = ah_local_db::Database::open_sqlite_path(&db, &Default::default())
        .await
        .expect("migrate the daemon database");
    let store = ah_local_db::session_events::SessionEventStore::new(database.pool());
    let mut earlier = earlier_session_events();
    earlier[0] = SessionEvent::AgentSessionReport(SessionAgentSessionReportEvent {
        agent: agent.as_bytes().to_vec(),
        native_session_id: native_id.as_bytes().to_vec(),
        total_cost_micro_usd: None,
        resumed: false,
        timestamp: 1_794_300_000_000,
        source: b"session-file".to_vec(),
    });
    let earlier_session = format!("session-{agent}-earlier");
    for event in earlier {
        let (kind, payload) = ah_rest_api_contract::durable_session_event(&event).expect("json");
        store.append(&earlier_session, &kind, Some(&payload)).await.expect("append");
    }
    let lineage = ah_tui::lineage::resolve_lineage(
        database.pool(),
        &format!("session-{agent}-now"),
        &reports.iter().map(|report| report.native_session_id.clone()).collect(),
        resumed,
    )
    .await
    .expect("resolve")
    .expect("a lineage");
    assert_eq!(lineage.sessions, 1, "{lineage:?}");
    let expected = 0.4 * opus_input_rate();
    assert!(
        (lineage.api_equivalent_usd - expected).abs() < 1e-9,
        "{lineage:?}"
    );
}

/// The thread every Codex case continues (a UUID, as Codex names threads).
const CODEX_THREAD: &str = "019a3f2e-1111-7222-8333-444455556666";

/// A non-interactive Codex thread of the same workspace, more recent than
/// [`CODEX_THREAD`]: `codex resume --last` does not list it.
const CODEX_EXEC_THREAD: &str = "019a3f2e-1111-7222-8333-777788889999";

/// A Codex home whose sessions hold the rollout of [`CODEX_THREAD`] (an
/// interactive `cli` session of `work`, with its earlier turns), then, more
/// recent, that of [`CODEX_EXEC_THREAD`] (an `exec` one), and a script
/// standing in for Codex that appends the new turn to [`CODEX_THREAD`]'s
/// rollout as Codex does on a resume. Returns the Codex home and the script.
fn codex_resume_fixture(dir: &Path, work: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let codex_home = dir.join("codex-home");
    std::fs::create_dir_all(codex_home.join("sessions")).expect("Codex sessions");
    let rollout = |thread: &str| {
        codex_home
            .join("sessions")
            .join(format!("rollout-2026-11-09T09-00-00-{thread}.jsonl"))
    };
    std::fs::write(
        rollout(CODEX_THREAD),
        codex_rollout(CODEX_THREAD, work, "cli"),
    )
    .expect("rollout");
    let exec = rollout(CODEX_EXEC_THREAD);
    std::fs::write(&exec, codex_rollout(CODEX_EXEC_THREAD, work, "exec")).expect("rollout");
    std::fs::File::options()
        .write(true)
        .open(&exec)
        .and_then(|file| file.set_modified(std::time::SystemTime::now()))
        .expect("the exec thread is the most recent");
    let turn = dir.join("turn.jsonl");
    std::fs::write(
        &turn,
        serde_json::json!({
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "type": "response_item",
            "payload": {"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": NEW_TURN}]},
        })
        .to_string()
            + "\n",
    )
    .expect("the new turn");
    let codex = agent_script(
        dir,
        "codex",
        &format!(
            "#!/bin/sh\nsleep 0.3\ncat '{}' >> \"$CODEX_HOME\"/sessions/rollout-2026-11-09T09-00-00-{CODEX_THREAD}.jsonl\nsleep 2\n",
            turn.display()
        ),
    );
    (codex_home, codex)
}

/// LRC-AREQ2 for Codex, through both recorder loops (`--headless`, the
/// recorder's own loop, and `--passthrough --headless`, the passthrough
/// recorder's), for `codex resume <thread>` and `codex exec resume
/// <thread>`: the thread's rollout exists before the launch with its earlier
/// turns, the agent (a script named `codex`) appends the new turn to it as
/// Codex does, and the launch is recorded with the thread as its native
/// session id, from the launch arguments, stamped resumed; the resolver
/// finds the earlier session that ran the same thread, and the lineage total
/// is that session's cost. The recorder follows the thread from its length
/// at launch (rule 4's exception for a session the launch continues), so the
/// new turn is recorded and none of the history.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_codex_resume_reports_its_thread() {
    for (passthrough, resume) in [
        (false, vec!["resume", CODEX_THREAD]),
        (true, vec!["resume", CODEX_THREAD]),
        (false, vec!["exec", "resume", CODEX_THREAD]),
        (true, vec!["exec", "resume", CODEX_THREAD]),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("workspace");
        let (codex_home, codex) = codex_resume_fixture(dir.path(), &work);
        let out = dir.path().join("codex.ahr");
        let diagnostics = record_headless(
            "codex",
            passthrough,
            (&codex, &resume),
            ("CODEX_HOME", &codex_home),
            (&work, &dir.path().join("ah-home"), &out),
        )
        .await;
        let reports = recorded_reports(&out);
        let report = reports
            .iter()
            .find(|report| report.native_session_id == CODEX_THREAD)
            .unwrap_or_else(|| panic!("no report of the thread: {reports:?}\n{diagnostics}"));
        assert_eq!(report.agent, "codex", "{diagnostics}");
        assert!(report.resumed, "`codex resume` resumes: {reports:?}");
        assert_eq!(report.source, "launch-arguments", "{reports:?}");
        assert_eq!(
            reports.len(),
            1,
            "the followed thread's header does not report it again: {reports:?}"
        );
        assert_only_the_new_turn_was_recorded(&out, CODEX_HISTORY, &diagnostics);
        assert_lineage_covers_the_earlier_session(dir.path(), "codex", CODEX_THREAD, &reports)
            .await;
    }
}

/// The recording `out` holds the agent's new turn and nothing of the
/// session's history (`history`, a text only the history holds).
fn assert_only_the_new_turn_was_recorded(out: &Path, history: &str, diagnostics: &str) {
    let recorded = recorded_agent_events(out);
    assert!(
        recorded.contains(NEW_TURN),
        "the new turn was not recorded:\n{recorded}\n{diagnostics}"
    );
    assert!(
        !recorded.contains(history),
        "the session's history was recorded:\n{recorded}\n{diagnostics}"
    );
}

/// LRC-AREQ2 for `codex resume --last` and `codex exec resume --last`,
/// through both recorder loops: the arguments name no thread, so the
/// recorder names the one Codex picks before spawn (rule 4's approved
/// exception, AHR-Event-Fusion.md § Native Session Ownership Invariant): the
/// workspace's most recently updated interactive thread for `codex resume
/// --last`, not the more recent `exec` thread, which it does not list;
/// `codex exec resume --last` lists every source, so the fixture's `exec`
/// thread is the one it continues, and the script appends to that one
/// instead. The thread is followed from its length at launch once the agent
/// appends to it, so only the new turn is recorded, and its header reports
/// the thread (`source: session-file`, stamped resumed); the lineage total
/// is the earlier session's cost.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_codex_last_resume_reports_the_thread_it_continues() {
    for (passthrough, resume, thread) in [
        (false, vec!["resume", "--last"], CODEX_THREAD),
        (true, vec!["resume", "--last"], CODEX_THREAD),
        (
            false,
            vec!["exec", "resume", "--last", "go on"],
            CODEX_EXEC_THREAD,
        ),
        (
            true,
            vec!["exec", "resume", "--last", "go on"],
            CODEX_EXEC_THREAD,
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("workspace");
        let (codex_home, codex) = codex_resume_fixture(dir.path(), &work);
        if thread == CODEX_EXEC_THREAD {
            // The script appends to the thread `codex exec resume --last`
            // continues.
            let script = std::fs::read_to_string(&codex)
                .expect("the script")
                .replace(CODEX_THREAD, CODEX_EXEC_THREAD);
            std::fs::write(&codex, script).expect("rewrite the script");
        }
        let out = dir.path().join("codex.ahr");
        let diagnostics = record_headless(
            "codex",
            passthrough,
            (&codex, &resume),
            ("CODEX_HOME", &codex_home),
            (&work, &dir.path().join("ah-home"), &out),
        )
        .await;
        let reports = recorded_reports(&out);
        let report = reports
            .iter()
            .find(|report| report.native_session_id == thread)
            .unwrap_or_else(|| panic!("no report of {thread}: {reports:?}\n{diagnostics}"));
        assert_eq!(report.agent, "codex", "{diagnostics}");
        assert!(report.resumed, "`--last` resumes: {reports:?}");
        assert_eq!(report.source, "session-file", "{reports:?}");
        assert_eq!(
            reports.len(),
            1,
            "only the continued thread is reported: {reports:?}"
        );
        assert_only_the_new_turn_was_recorded(&out, CODEX_HISTORY, &diagnostics);
        assert_lineage_covers_the_earlier_session(dir.path(), "codex", thread, &reports).await;
    }
}

/// OpenCode's JSON store as OpenCode 1.1.x writes a session
/// (`storage/session/<projectID>/<id>.json`, `storage/message/<id>/msg_*.json`,
/// `storage/part/<messageID>/prt_*.json`; the shapes the watcher's module
/// documentation gives, `crates/ah-agents/src/session_watchers/opencode.rs`),
/// with one turn (`message`, its text part `text`) created at `created` ms,
/// laid out under `root` (`$XDG_DATA_HOME/opencode`, or a staging copy a
/// script merges into it). `third-party/opencode` is the archived Go project
/// of the same name, not the TypeScript OpenCode whose store this is.
fn opencode_store(
    root: &Path,
    session: &str,
    cwd: &Path,
    (message, text): (&str, &str),
    created: i64,
) {
    let write = |relative: &str, value: serde_json::Value| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("store dir");
        std::fs::write(&path, value.to_string()).expect("write the store");
    };
    write(
        &format!("storage/session/global/{session}.json"),
        serde_json::json!({
            "id": session,
            "slug": "quick-canyon",
            "version": "1.1.23",
            "projectID": "global",
            "directory": cwd,
            "title": "New session",
            "time": {"created": created, "updated": created},
            "summary": {"additions": 0, "deletions": 0, "files": 0},
        }),
    );
    write(
        &format!("storage/message/{session}/{message}.json"),
        serde_json::json!({
            "id": message,
            "sessionID": session,
            "role": "user",
            "time": {"created": created},
            "agent": "build",
        }),
    );
    write(
        &format!("storage/part/{message}/prt_{message}.json"),
        serde_json::json!({
            "id": format!("prt_{message}"),
            "sessionID": session,
            "messageID": message,
            "type": "text",
            "text": text,
        }),
    );
}

/// The earlier turn of every OpenCode session the cases continue.
const OPENCODE_HISTORY: &str = "Continue the refactor";

/// An OpenCode data home whose JSON store holds `ses_resumed`, a session of
/// `work` with its earlier turn (a day old), and, more recent, a sub-agent's
/// session of it (`parentID`) and a session of another directory; and a
/// script standing in for OpenCode that adds the new turn to `ses_resumed`
/// and rewrites its session file, as OpenCode does. Returns the data home
/// and the script.
fn opencode_resume_fixture(dir: &Path, work: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let data_home = dir.join("data");
    let root = data_home.join("opencode");
    std::fs::create_dir_all(&root).expect("OpenCode's data dir");
    let day_ago = (chrono::Utc::now() - chrono::Duration::days(1)).timestamp_millis();
    opencode_store(
        &root,
        "ses_resumed",
        work,
        ("msg_001", OPENCODE_HISTORY),
        day_ago,
    );
    let hour_ago = (chrono::Utc::now() - chrono::Duration::hours(1)).timestamp_millis();
    opencode_store(
        &root,
        "ses_child",
        work,
        ("msg_101", "CHILD-HISTORY"),
        hour_ago,
    );
    let child = root.join("storage/session/global/ses_child.json");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&child).expect("child")).expect("json");
    value["parentID"] = "ses_resumed".into();
    std::fs::write(&child, value.to_string()).expect("the child's parent");
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("another directory");
    opencode_store(
        &root,
        "ses_elsewhere",
        &elsewhere,
        ("msg_201", "ELSEWHERE"),
        hour_ago,
    );
    // The new turn the agent writes, staged for the script to merge in.
    let store = dir.join("store");
    let now = (chrono::Utc::now() + chrono::Duration::seconds(30)).timestamp_millis();
    opencode_store(&store, "ses_resumed", work, ("msg_002", NEW_TURN), now);
    let opencode = agent_script(
        dir,
        "opencode",
        &format!(
            "#!/bin/sh\nsleep 0.3\ncp -R '{}/storage' \"$XDG_DATA_HOME/opencode/\"\nsleep 2\n",
            store.display()
        ),
    );
    (data_home, opencode)
}

/// LRC-AREQ2 for OpenCode, through both recorder loops, for `opencode
/// --session <id>`, `-s <id>` and `--session=<id>` ("session id to
/// continue", OpenCode 1.14.31's CLI): the session and its earlier turn
/// exist in OpenCode's JSON store (`$XDG_DATA_HOME/opencode`) before the
/// launch, the agent (a script named `opencode`) adds the new turn and
/// rewrites the session file, and the launch is recorded with the session's
/// id as its native session id, from the launch arguments, stamped resumed;
/// the resolver finds the earlier session that reported the same id, and
/// the lineage total is that session's cost. Only the new turn is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_opencode_session_reports_its_id() {
    for (passthrough, resume) in [
        (false, vec!["--session", "ses_resumed"]),
        (true, vec!["--session", "ses_resumed"]),
        (false, vec!["-s", "ses_resumed"]),
        (true, vec!["--session=ses_resumed"]),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("workspace");
        let work = work.canonicalize().expect("canonical workspace");
        let (data_home, opencode) = opencode_resume_fixture(dir.path(), &work);
        let out = dir.path().join("opencode.ahr");
        let diagnostics = record_headless(
            "opencode",
            passthrough,
            (&opencode, &resume),
            ("XDG_DATA_HOME", &data_home),
            (&work, &dir.path().join("ah-home"), &out),
        )
        .await;
        let reports = recorded_reports(&out);
        let report = reports
            .iter()
            .find(|report| report.native_session_id == "ses_resumed")
            .unwrap_or_else(|| panic!("no report of the session: {reports:?}\n{diagnostics}"));
        assert_eq!(report.agent, "opencode", "{diagnostics}");
        assert_eq!(report.source, "launch-arguments", "{reports:?}");
        assert!(
            report.resumed,
            "`opencode --session` continues: {reports:?}"
        );
        assert_eq!(
            reports.len(),
            1,
            "the followed session's header does not report it again: {reports:?}"
        );
        assert_only_the_new_turn_was_recorded(&out, OPENCODE_HISTORY, &diagnostics);
        assert_lineage_covers_the_earlier_session(dir.path(), "opencode", "ses_resumed", &reports)
            .await;
    }
}

/// LRC-AREQ2 for `opencode --continue` and `-c` ("continue the last
/// session"), through both recorder loops: the arguments name no session,
/// so the recorder names the one OpenCode picks before spawn (rule 4's
/// approved exception): the workspace's most recently updated session
/// without a parent, not the more recent sub-agent's session nor another
/// directory's. Once the agent adds the new turn, the session is followed
/// with only the messages created since the launch, and its header reports
/// it (`source: session-file`, stamped resumed); the lineage total is the
/// earlier session's cost.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_opencode_continue_reports_the_session_it_continues() {
    for (passthrough, resume) in [
        (false, vec!["--continue"]),
        (true, vec!["--continue"]),
        (false, vec!["-c"]),
        (true, vec!["-c"]),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("workspace");
        let work = work.canonicalize().expect("canonical workspace");
        let (data_home, opencode) = opencode_resume_fixture(dir.path(), &work);
        let out = dir.path().join("opencode.ahr");
        let diagnostics = record_headless(
            "opencode",
            passthrough,
            (&opencode, &resume),
            ("XDG_DATA_HOME", &data_home),
            (&work, &dir.path().join("ah-home"), &out),
        )
        .await;
        let reports = recorded_reports(&out);
        let report = reports
            .iter()
            .find(|report| report.native_session_id == "ses_resumed")
            .unwrap_or_else(|| panic!("no report of the session: {reports:?}\n{diagnostics}"));
        assert_eq!(report.agent, "opencode", "{diagnostics}");
        assert_eq!(report.source, "session-file", "{reports:?}");
        assert!(report.resumed, "`--continue` continues: {reports:?}");
        assert_eq!(
            reports.len(),
            1,
            "only the continued session is reported: {reports:?}"
        );
        assert_only_the_new_turn_was_recorded(&out, OPENCODE_HISTORY, &diagnostics);
        assert_lineage_covers_the_earlier_session(dir.path(), "opencode", "ses_resumed", &reports)
            .await;
    }
}
