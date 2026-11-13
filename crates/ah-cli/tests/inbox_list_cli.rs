// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah inbox list` against a real REST server (`specs/CLI/inbox.md`; Inbox
//! Prioritization M4). The server is the crate's real `RestHarness` over a
//! real database; sessions are driven by pushing the events a recorder
//! reports through its session store. The `ah` binary runs as a user would
//! run it, with `--server` naming the server and an isolated home, so no
//! configuration or daemon of the host is involved. Nothing is mocked.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::process::Output;
use std::sync::Arc;

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::{SessionAgentQuestionKind, SessionEvent};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-inbox-list-cli-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn now_millis() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).expect("positive time")
}

async fn session(
    harness: &RestHarness,
    priority: SessionPriority,
    events: Vec<SessionEvent>,
) -> String {
    let mut request = RestHarness::sample_task_request();
    request.priority = Some(priority);
    let id = harness
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    for event in events {
        harness.session_store.add_session_event(&id, event).await.expect("store event");
    }
    id
}

/// Run `ah <args>` against `server` with an isolated home.
fn ah(home: &std::path::Path, server: &str, args: &[&str], log: &mut TestLog) -> Output {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .args(["--server", server])
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_RUNTIME_DIR", home)
        .reliable_output()
        .expect("run ah");
    log.record(format!(
        "ah {args:?}: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    output
}

/// `ah inbox list` prints the server's order with each item's explanation and
/// question; `--json` prints the items as the server serves them; `--kind`
/// keeps the matching items with their overall positions; an unknown kind is
/// refused before anything is asked of the server.
///
/// @tag inbox-prioritization
/// @tag cli
/// @spec specs/CLI/inbox.md#ah-inbox-list
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_cli_inbox_list_prints_the_server_order() {
    let mut log = TestLog::new("order");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let home = tempfile::tempdir().expect("home");
    let now = now_millis();
    // Parked an hour ago at normal; asked a question two hours ago at high.
    let ended = session(
        &harness,
        SessionPriority::Normal,
        vec![SessionEvent::session_awaiting_input(
            "claude-stop-hook",
            now - 3_600_000,
        )],
    )
    .await;
    let asked = session(
        &harness,
        SessionPriority::High,
        vec![
            SessionEvent::agent_question(
                "q-1",
                SessionAgentQuestionKind::FreeForm,
                "Which branch should I rebase onto?\nmain or agents?",
                &[],
                now - 7_200_000,
            ),
            SessionEvent::session_awaiting_input("q-1", now - 7_200_000),
        ],
    )
    .await;
    let _working = session(&harness, SessionPriority::Urgent, vec![]).await;
    log.record(format!(
        "server {} ended {ended} asked {asked}",
        harness.rest_url
    ));

    let output = ah(home.path(), &harness.rest_url, &["inbox", "list"], &mut log);
    assert!(output.status.success(), "ah inbox list succeeds");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "two items and the question line: {stdout}");
    assert!(lines[0].starts_with(" 1. question"), "{stdout}");
    assert!(
        lines[0].contains(&asked) && lines[0].ends_with("High priority · waiting 2 hours"),
        "{stdout}"
    );
    assert_eq!(lines[1], "    ? Which branch should I rebase onto?");
    assert!(lines[2].starts_with(" 2. turn ended"), "{stdout}");
    assert!(
        lines[2].contains(&ended) && lines[2].ends_with("Normal priority · waiting 1 hour"),
        "{stdout}"
    );

    let output = ah(
        home.path(),
        &harness.rest_url,
        &["--json", "inbox", "list"],
        &mut log,
    );
    assert!(output.status.success());
    let items: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON items");
    let ids: Vec<&str> = items
        .as_array()
        .expect("an array of items")
        .iter()
        .map(|item| item["session"]["id"].as_str().expect("session id"))
        .collect();
    assert_eq!(ids, [asked.as_str(), ended.as_str()]);
    assert_eq!(items[0]["kind"], "blocked_question");
    assert_eq!(items[1]["explanation"], "Normal priority · waiting 1 hour");

    let output = ah(
        home.path(),
        &harness.rest_url,
        &["--json", "inbox", "list", "--kind", "ended_turn"],
        &mut log,
    );
    assert!(output.status.success());
    let items: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON items");
    assert_eq!(items.as_array().map(Vec::len), Some(1));
    assert_eq!(items[0]["session"]["id"], ended.as_str());
    assert_eq!(
        items[0]["position"], 2,
        "a filtered item keeps its place in the whole inbox"
    );

    let output = ah(
        home.path(),
        &harness.rest_url,
        &["inbox", "list", "--kind", "critical"],
        &mut log,
    );
    assert!(!output.status.success(), "an unknown kind is refused");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown inbox item kind \"critical\""),
        "the refusal names the kind"
    );
    harness.shutdown();
}
