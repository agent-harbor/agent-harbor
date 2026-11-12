// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status-line command against a real recorder IPC server on a temporary
//! socket (no stand-in for the recorder), with real shell commands as the
//! user's status line.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::*;

/// Claude Code's status-line input as its documentation shows it
/// (<https://code.claude.com/docs/en/statusline>), `prompt_cache` included.
const INPUT: &str = r#"{
  "hook_event_name": "Status",
  "session_id": "abc123",
  "transcript_path": "/home/user/.claude/projects/work/abc123.jsonl",
  "model": {"id": "claude-opus-4-1", "display_name": "Opus"},
  "cost": {
    "total_cost_usd": 0.01234,
    "total_duration_ms": 45000,
    "total_api_duration_ms": 2300,
    "total_lines_added": 156,
    "total_lines_removed": 23
  },
  "workspace": {"current_dir": "/work", "project_dir": "/work"},
  "prompt_cache": {
    "warm": true,
    "caching_observed": true,
    "ttl": "1h",
    "expires_at": 1738429200,
    "requests": 14,
    "misses": 2,
    "hit_ratio": 0.91,
    "recache_tokens_if_cold": 45000
  }
}"#;

/// A recorder IPC server that answers every cache report and agent session
/// report and hands them over.
async fn recorder() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    tokio::sync::mpsc::UnboundedReceiver<SessionAgentCacheReportEvent>,
    tokio::sync::mpsc::UnboundedReceiver<SessionAgentSessionReportEvent>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("recorder.sock");
    let (_server, mut commands) = ah_recorder::ipc::IpcServer::start(
        ah_recorder::ipc::IpcServerConfig {
            socket_path: socket.clone(),
            daemon_spawner: None,
        },
        Arc::new(AtomicU64::new(0)),
    )
    .await
    .expect("start the recorder IPC server");
    let (reports_tx, reports) = tokio::sync::mpsc::unbounded_channel();
    let (sessions_tx, sessions) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        // Keep the server alive with its command loop.
        let _server = _server;
        while let Some(command) = commands.recv().await {
            match command {
                ah_recorder::ipc::IpcCommand::CacheReport {
                    report,
                    response_tx,
                } => {
                    let _ = reports_tx.send(report);
                    let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, 0));
                }
                ah_recorder::ipc::IpcCommand::AgentSessionReport {
                    report,
                    response_tx,
                } => {
                    let _ = sessions_tx.send(report);
                    let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, 0));
                }
                other => panic!("only cache and session reports are sent: {other:?}"),
            }
        }
    });
    (dir, socket, reports, sessions)
}

/// Given the status-line JSON Claude Code documents, the command forwards
/// `warm`, `ttl`, `expires_at` and `recache_tokens_if_cold` to the recorder
/// and prints the user's status line, run with the same input, unchanged.
/// Malformed input, or input without `prompt_cache`, forwards nothing and
/// still prints; without a user status line it prints nothing.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[tokio::test]
async fn test_status_line_command_forwards_prompt_cache_fields() {
    let (_dir, socket, mut reports, _sessions) = recorder().await;
    let now_ms = 1_738_425_600_123;

    let output = status_line(
        INPUT.as_bytes(),
        Some(&socket),
        Some("cat >/dev/null; printf 'user line'"),
        now_ms,
    )
    .await;
    assert_eq!(output, b"user line", "the user's output, unchanged");
    let report = reports.try_recv().expect("the report reached the recorder");
    assert_eq!(
        report,
        SessionAgentCacheReportEvent {
            warm: true,
            ttl_secs: Some(3600),
            expires_at: Some(1_738_429_200),
            recache_tokens_if_cold: Some(45_000),
            timestamp: now_ms,
        }
    );

    // The user's command reads the same input Claude Code gave.
    let echoed = status_line(INPUT.as_bytes(), Some(&socket), Some("cat"), now_ms).await;
    assert_eq!(echoed, INPUT.as_bytes());
    reports.try_recv().expect("forwarded again");

    // Malformed input, and input from a Claude Code without the field:
    // nothing forwarded, the user's line still printed.
    for input in [
        &b"not json"[..],
        br#"{"model": {"id": "x"}}"#,
        br#"{"prompt_cache": {"ttl": "1h"}}"#,
    ] {
        let output = status_line(input, Some(&socket), Some("printf 'user line'"), now_ms).await;
        assert_eq!(output, b"user line", "{}", String::from_utf8_lossy(input));
    }
    assert!(reports.try_recv().is_err(), "nothing forwarded from those");

    // `null` fields (a response with no cache tokens) are absent, not zero.
    let cold = br#"{"prompt_cache": {"warm": false, "ttl": "5m", "expires_at": null, "recache_tokens_if_cold": null}}"#;
    assert!(
        status_line(cold, Some(&socket), None, now_ms).await.is_empty(),
        "no user line"
    );
    let report = reports.try_recv().expect("the cold report reached the recorder");
    assert_eq!(
        (
            report.warm,
            report.ttl_secs,
            report.expires_at,
            report.recache_tokens_if_cold
        ),
        (false, Some(300), None, None)
    );

    // No recorder: the status line is still printed.
    let output = status_line(INPUT.as_bytes(), None, Some("printf 'user line'"), now_ms).await;
    assert_eq!(output, b"user line");
}

#[test]
fn test_status_line_ttl_spellings() {
    assert_eq!(ttl_secs("5m"), Some(300));
    assert_eq!(ttl_secs("1h"), Some(3600));
    assert_eq!(ttl_secs("30s"), Some(30));
    assert_eq!(ttl_secs("1d"), None);
    assert_eq!(ttl_secs("h"), None);
    assert_eq!(ttl_secs(""), None);
}

/// The user's line is shown as Claude Code would show it: only after it exits
/// 0; nothing when it fails or outlasts its deadline (it is stopped); a line
/// longer than a pipe holds, printed before the input is read, still arrives;
/// and a chained line that is this command is not run again.
#[tokio::test]
async fn test_status_line_runs_the_users_line_as_claude_code_would() {
    let input = INPUT.as_bytes();
    assert!(
        run_chain("printf 'partial'; exit 1", input, CHAIN_DEADLINE).await.is_empty(),
        "a failing line shows nothing"
    );
    let started = std::time::Instant::now();
    assert!(
        run_chain("sleep 30; printf late", input, Duration::from_millis(300))
            .await
            .is_empty(),
        "a hanging line shows nothing"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "and is stopped at its deadline, not waited on: {:?}",
        started.elapsed()
    );
    let long = run_chain(
        "head -c 200000 /dev/zero | tr '\\0' x; cat >/dev/null",
        input,
        CHAIN_DEADLINE,
    )
    .await;
    assert_eq!(long.len(), 200_000, "a long line arrives whole");
    assert!(
        status_line(input, None, Some("/usr/bin/ah agent status-line"), 0)
            .await
            .is_empty(),
        "Agent Harbor's own status line is not chained into itself"
    );
}

/// A user line stopped at its deadline leaves nothing running: what it
/// started dies with it (its own process group).
#[cfg(unix)]
#[tokio::test]
async fn test_status_line_stops_everything_the_users_line_started() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("child.pid");
    let command = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
    assert!(run_chain(&command, b"{}", Duration::from_millis(500)).await.is_empty());
    let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
        .expect("the line recorded its child")
        .trim()
        .parse()
        .expect("a pid");
    let gone_by = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: signal 0 only probes the pid.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        if !alive {
            break;
        }
        assert!(
            std::time::Instant::now() < gone_by,
            "the line's child {pid} still runs after the line was stopped"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// LRC-AREQ2: the status-line input's `session_id` and `cost.total_cost_usd`
/// (Claude Code's own running total, the cost popup's cross-check) reach the
/// recorder as the session's agent session report, the total in millionths
/// of a dollar. Input without a session forwards none; a missing total is
/// absent, not zero.
#[tokio::test]
async fn test_status_line_command_forwards_the_agent_session_and_its_total() {
    let (_dir, socket, _reports, mut sessions) = recorder().await;
    let now_ms = 1_738_425_600_123;
    status_line(INPUT.as_bytes(), Some(&socket), None, now_ms).await;
    let report = sessions.try_recv().expect("the session report reached the recorder");
    assert_eq!(
        report,
        SessionAgentSessionReportEvent {
            agent: b"claude".to_vec(),
            native_session_id: b"abc123".to_vec(),
            total_cost_micro_usd: Some(12_340),
            resumed: false,
            timestamp: now_ms,
            source: b"status-line".to_vec(),
        }
    );
    status_line(br#"{"session_id": "s2"}"#, Some(&socket), None, now_ms).await;
    let report = sessions.try_recv().expect("a report without a total");
    assert_eq!(report.total_cost_micro_usd, None);
    for input in [&b"not json"[..], br#"{"cost": {"total_cost_usd": 1.0}}"#] {
        status_line(input, Some(&socket), None, now_ms).await;
    }
    assert!(sessions.try_recv().is_err(), "nothing without a session id");
}
