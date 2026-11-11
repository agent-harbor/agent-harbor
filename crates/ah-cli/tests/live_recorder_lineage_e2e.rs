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
//! session and rewrites its session file. The recorder does not read that
//! pre-existing file (`specs/AHR-Event-Fusion.md` § Native Session Ownership
//! Invariant, rule 4): the native id comes from the launch's own arguments,
//! which name the session (`codex resume <uuid>`, `opencode --session <id>`).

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
/// thread `codex resume <id>` keeps), then the conversation lines of the
/// recorder's Codex fixture (`ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl`).
/// Stamped a day ago and in `cwd`: the earlier launch's rollout, which the
/// resumed launch continues.
fn codex_rollout(thread: &str, cwd: &Path) -> String {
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
            "source": "cli",
        },
    });
    let fixture = include_str!("../../ah-tui/tests/fixtures/dual_ui/codex.rollout.jsonl");
    let body = fixture.lines().skip(1).collect::<Vec<_>>().join("\n");
    format!("{header}\n{body}\n")
}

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

/// The thread every Codex case continues (a UUID, as Codex names threads).
const CODEX_THREAD: &str = "019a3f2e-1111-7222-8333-444455556666";

/// LRC-AREQ2 for Codex, through both recorder loops (`--headless`, the
/// recorder's own loop, and `--passthrough --headless`, the passthrough
/// recorder's), for `codex resume <thread>` and `codex exec resume <thread>`:
/// the thread's rollout exists before the launch with its earlier turns, the
/// agent (a script named `codex`) appends the new turn to it as Codex does,
/// and the launch is recorded with the thread as its native session id,
/// from the launch arguments, stamped resumed; the resolver finds the
/// earlier session that ran the same thread, and the lineage total is that
/// session's cost.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_codex_resume_reports_its_thread() {
    for (passthrough, resume) in [
        (false, vec!["resume", CODEX_THREAD]),
        (true, vec!["resume", CODEX_THREAD]),
        (false, vec!["exec", "resume", CODEX_THREAD]),
        (true, vec!["exec", "resume", CODEX_THREAD]),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex-home");
        std::fs::create_dir_all(codex_home.join("sessions")).expect("Codex sessions");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("workspace");
        // The thread's rollout, with its earlier turns, before the launch.
        std::fs::write(
            codex_home
                .join("sessions")
                .join(format!("rollout-2026-11-09T09-00-00-{CODEX_THREAD}.jsonl")),
            codex_rollout(CODEX_THREAD, &work),
        )
        .expect("rollout");
        let turn = dir.path().join("turn.jsonl");
        std::fs::write(
            &turn,
            serde_json::json!({
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "type": "response_item",
                "payload": {"type": "message", "role": "user",
                            "content": [{"type": "input_text", "text": "Continue"}]},
            })
            .to_string()
                + "\n",
        )
        .expect("the new turn");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let codex = bin.join("codex");
        std::fs::write(
            &codex,
            format!(
                "#!/bin/sh\nsleep 0.3\ncat '{}' >> \"$CODEX_HOME\"/sessions/rollout-2026-11-09T09-00-00-{CODEX_THREAD}.jsonl\nsleep 2\n",
                turn.display()
            ),
        )
        .expect("write the agent");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755))
                .expect("make the agent executable");
        }
        let out = dir.path().join("codex.ahr");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command.args(["agent", "record", "--agent-software", "codex", "--headless"]);
        if passthrough {
            command.arg("--passthrough");
        }
        command
            .args(["--session-id", "session-codex-now", "--out-file"])
            .arg(&out)
            .arg("--env")
            .arg(format!("CODEX_HOME={}", codex_home.display()))
            .arg("--")
            .arg(&codex)
            .args(&resume);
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
                .env("AH_HOME", dir.path().join("ah-home"))
                .env("CODEX_HOME", &codex_home)
                .current_dir(&work)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("the recorder finishes")
        .expect("run the recorder");
        let diagnostics = format!(
            "passthrough={passthrough} resume={resume:?} status={}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .take(60)
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(output.status.success(), "{diagnostics}");
        let reports = recorded_reports(&out);
        let report = reports
            .iter()
            .find(|report| report.native_session_id == CODEX_THREAD)
            .unwrap_or_else(|| panic!("no report of the thread: {reports:?}\n{diagnostics}"));
        assert_eq!(report.agent, "codex", "{diagnostics}");
        assert!(report.resumed, "`codex resume` resumes: {reports:?}");
        assert_eq!(report.source, "launch-arguments", "{reports:?}");

        // The earlier session that ran the same thread, as the daemon stores it.
        let db = dir.path().join("daemon.sqlite");
        let database = ah_local_db::Database::open_sqlite_path(&db, &Default::default())
            .await
            .expect("migrate the daemon database");
        let store = ah_local_db::session_events::SessionEventStore::new(database.pool());
        let mut earlier = earlier_session_events();
        earlier[0] = SessionEvent::AgentSessionReport(SessionAgentSessionReportEvent {
            agent: b"codex".to_vec(),
            native_session_id: CODEX_THREAD.as_bytes().to_vec(),
            total_cost_micro_usd: None,
            resumed: false,
            timestamp: 1_794_300_000_000,
            source: b"session-file".to_vec(),
        });
        for event in earlier {
            let (kind, payload) =
                ah_rest_api_contract::durable_session_event(&event).expect("json");
            store
                .append("session-codex-earlier", &kind, Some(&payload))
                .await
                .expect("append");
        }
        let lineage = ah_tui::lineage::resolve_lineage(
            database.pool(),
            "session-codex-now",
            &reports.iter().map(|report| report.native_session_id.clone()).collect(),
            report.resumed,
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
}

/// OpenCode's JSON store as OpenCode 1.1.x writes a session
/// (`storage/session/<projectID>/<id>.json`, `storage/message/<id>/msg_*.json`,
/// `storage/part/<messageID>/prt_*.json`; the shapes the watcher's module
/// documentation gives, `crates/ah-agents/src/session_watchers/opencode.rs`),
/// with one turn (`message`, its text part) created at `created` ms, laid out
/// under `root` (`$XDG_DATA_HOME/opencode`, or a staging copy a script merges
/// into it). `third-party/opencode` is the archived Go project of the same
/// name, not the TypeScript OpenCode whose store this is.
fn opencode_store(root: &Path, session: &str, cwd: &Path, message: &str, created: i64) {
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
            "text": "Continue the refactor",
        }),
    );
}

/// LRC-AREQ2 for OpenCode, through both recorder loops, for `opencode
/// --session <id>`, `-s <id>` and `--session=<id>` ("session id to
/// continue", OpenCode 1.14.31's CLI): the session and its earlier turn
/// exist in OpenCode's JSON store (`$XDG_DATA_HOME/opencode`) before the
/// launch, the agent (a script named `opencode`) adds the new turn and
/// rewrites the session file, and the launch is recorded with the session's
/// id as its native session id, from the launch arguments, stamped resumed;
/// the resolver finds the earlier session that reported the same id, and
/// the lineage total is that session's cost.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_opencode_session_reports_its_id() {
    for (passthrough, resume) in [
        (false, vec!["--session", "ses_resumed"]),
        (true, vec!["--session", "ses_resumed"]),
        (false, vec!["-s", "ses_resumed"]),
        (true, vec!["--session=ses_resumed"]),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_home = dir.path().join("data");
        std::fs::create_dir_all(data_home.join("opencode")).expect("OpenCode's data dir");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("workspace");
        let work = work.canonicalize().expect("canonical workspace");
        // The session and its earlier turn, before the launch.
        let day_ago = (chrono::Utc::now() - chrono::Duration::days(1)).timestamp_millis();
        opencode_store(
            &data_home.join("opencode"),
            "ses_resumed",
            &work,
            "msg_001",
            day_ago,
        );
        // The new turn the agent writes, staged for the script to merge in.
        let store = dir.path().join("store");
        let now = (chrono::Utc::now() + chrono::Duration::seconds(30)).timestamp_millis();
        opencode_store(&store, "ses_resumed", &work, "msg_002", now);
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let opencode = bin.join("opencode");
        std::fs::write(
            &opencode,
            format!(
                "#!/bin/sh\nsleep 0.3\ncp -R '{}/storage' \"$XDG_DATA_HOME/opencode/\"\nsleep 2\n",
                store.display()
            ),
        )
        .expect("write the agent");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755))
                .expect("make the agent executable");
        }
        let out = dir.path().join("opencode.ahr");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command.args([
            "agent",
            "record",
            "--agent-software",
            "opencode",
            "--headless",
        ]);
        if passthrough {
            command.arg("--passthrough");
        }
        command
            .args(["--session-id", "session-opencode-now", "--out-file"])
            .arg(&out)
            .arg("--env")
            .arg(format!("XDG_DATA_HOME={}", data_home.display()))
            .arg("--")
            .arg(&opencode)
            .args(&resume);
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
                .env("AH_HOME", dir.path().join("ah-home"))
                .env("XDG_DATA_HOME", &data_home)
                .current_dir(&work)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("the recorder finishes")
        .expect("run the recorder");
        let diagnostics = format!(
            "passthrough={passthrough} resume={resume:?} status={}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .take(60)
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(output.status.success(), "{diagnostics}");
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

        // The earlier session that ran the same OpenCode session, as the
        // daemon stores it.
        let db = dir.path().join("daemon.sqlite");
        let database = ah_local_db::Database::open_sqlite_path(&db, &Default::default())
            .await
            .expect("migrate the daemon database");
        let store = ah_local_db::session_events::SessionEventStore::new(database.pool());
        let mut earlier = earlier_session_events();
        earlier[0] = SessionEvent::AgentSessionReport(SessionAgentSessionReportEvent {
            agent: b"opencode".to_vec(),
            native_session_id: b"ses_resumed".to_vec(),
            total_cost_micro_usd: None,
            resumed: false,
            timestamp: 1_794_300_000_000,
            source: b"session-file".to_vec(),
        });
        for event in earlier {
            let (kind, payload) =
                ah_rest_api_contract::durable_session_event(&event).expect("json");
            store
                .append("session-opencode-earlier", &kind, Some(&payload))
                .await
                .expect("append");
        }
        let lineage = ah_tui::lineage::resolve_lineage(
            database.pool(),
            "session-opencode-now",
            &reports.iter().map(|report| report.native_session_id.clone()).collect(),
            report.resumed,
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
}
