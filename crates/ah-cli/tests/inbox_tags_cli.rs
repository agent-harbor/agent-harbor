// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah feedback tag`, `ah inbox tag` and `ah inbox list --tag/--search/--session`
//! against a real REST server (`specs/CLI/inbox.md`, `specs/CLI/snapshot.md`
//! § ah feedback; `specs/Agent-Feedback.md` § Tags, AFB-REQ8;
//! `specs/Inbox-Prioritization.md` § Searching the inbox).
//!
//! The server is the crate's real `RestHarness` over a real database. Two
//! tasks each raise feedback requests through the real REST route; the `ah`
//! binary then runs as a user would run it, with `--server` naming the server
//! and an isolated home, so no configuration or daemon of the host is
//! involved. `TMUX` and `TMUX_PANE` are unset and recording stubs of `tmux`
//! and the fleet tools come first on `PATH`; the test fails if any is called,
//! so it never reaches a live tmux server.
//!
//! # Mocks
//!
//! The task controller is the harness's recording `TestTaskController` (no
//! agent runs in a test). `tmux`, `fleet-campaign`, `fleet-ask`
//! and a `PATH`-resolved `ah` are recording stubs that fail. Everything the commands read and write is the
//! server's real store.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::process::Output;
use std::sync::Arc;

use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-inbox-tags-{name}-{}.log",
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

/// The commands that reach the person's live terminal multiplexer or fleet
/// panes. A test must never reach them: each is stubbed by a script that
/// records its call and fails ([`stub_live_tools`]).
const LIVE_TOOLS: &[&str] = &["tmux", "fleet-campaign", "fleet-ask", "ah"];

/// The directory of the recording stubs inside `home`.
fn stub_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join("stub-bin")
}

/// The file every stub appends its call to.
fn stub_calls(home: &std::path::Path) -> std::path::PathBuf {
    home.join("stub-calls.log")
}

/// Put a recording, failing stub of each of [`LIVE_TOOLS`] in `home`, for
/// [`ah`] to place first on `PATH`. The real `ah` under test is run by its
/// absolute path, so an `ah` found on `PATH` is a re-invocation this test
/// must see too.
fn stub_live_tools(home: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = stub_dir(home);
    std::fs::create_dir_all(&dir).expect("stub dir");
    let calls = stub_calls(home);
    for tool in LIVE_TOOLS {
        let path = dir.join(tool);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s %s\\n' {tool} \"$*\" >> '{}'\nexit 1\n",
                calls.display()
            ),
        )
        .expect("write stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod stub");
    }
}

/// The calls the stubs recorded (none, when nothing reached for a live tool).
fn recorded_stub_calls(home: &std::path::Path) -> String {
    std::fs::read_to_string(stub_calls(home)).unwrap_or_default()
}

/// Run `ah <args>` against `server` with an isolated home. `--server` follows
/// the subcommand's own arguments, as every `RestTargetArgs` command takes it.
/// `TMUX` and `TMUX_PANE` are removed and the recording stubs come first on
/// `PATH`, so nothing the command runs can reach a live tmux server or fleet
/// pane.
fn ah(home: &std::path::Path, server: &str, args: &[&str], log: &mut TestLog) -> Output {
    let path = std::env::join_paths(std::iter::once(stub_dir(home)).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .expect("PATH");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .args(["--server", server])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env("PATH", path)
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

/// A task with one session, created through the real REST route.
struct Task {
    id: String,
    session: String,
}

async fn create_task(harness: &RestHarness, prompt: &str) -> Task {
    let rest = RestClient::from_url(&harness.rest_url, AuthConfig::default()).expect("client");
    let mut request = RestHarness::sample_task_request();
    request.prompt = prompt.to_string();
    let task = rest.create_task(&request).await.expect("create task");
    let session = task.session_ids.first().cloned().expect("a session");
    Task {
        id: task.task_id,
        session,
    }
}

/// Raise a question on `task` with `tags`; the created request's id.
async fn raise(harness: &RestHarness, task: &Task, question: &str, tags: Value) -> String {
    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/tasks/{}/feedback",
            harness.rest_url, task.id
        ))
        .json(&json!({
            "type": "question",
            "question": question,
            "sessionId": task.session,
            "tags": tags,
        }))
        .send()
        .await
        .expect("raise feedback");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.expect("created request");
    body["id"].as_str().expect("request id").to_string()
}

/// The `async_feedback` items of `ah --json inbox list <extra>`, as
/// `(request id, inbox item id, position)`.
fn listed(
    home: &std::path::Path,
    server: &str,
    extra: &[&str],
    log: &mut TestLog,
) -> Vec<(String, String, u64)> {
    let mut args = vec!["--json", "inbox", "list"];
    args.extend_from_slice(extra);
    let output = ah(home, server, &args, log);
    assert!(output.status.success(), "ah {args:?} succeeds");
    let rows: Value = serde_json::from_slice(&output.stdout).expect("JSON rows");
    rows.as_array()
        .expect("an array")
        .iter()
        .filter(|row| row["kind"] == "async_feedback")
        .map(|row| {
            (
                row["requestId"].as_str().unwrap_or_default().to_string(),
                row["id"].as_str().unwrap_or_default().to_string(),
                row["position"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

fn requests(rows: &[(String, String, u64)]) -> Vec<String> {
    let mut ids: Vec<String> = rows.iter().map(|(request, _, _)| request.clone()).collect();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

/// `ah feedback tag` changes a request's tags (clear/set, then remove, then
/// add) and prints them as `#tag`s; `ah inbox tag` does the same by inbox
/// item id through the session route; `ah inbox list --tag/--search/--session`
/// lists only the matching items, each at its place in the whole inbox; a
/// search nothing matches lists nothing; a tag call that changes nothing is
/// refused before any request is sent.
///
/// Fails if a command drops or reorders an operation, if a filter lets a
/// non-matching item through (the untagged request and the second task's
/// request are the negative controls), or if a filtered item is renumbered.
///
/// @tag inbox-prioritization
/// @tag cli
/// @spec specs/CLI/inbox.md#ah-inbox-tag
/// @spec specs/CLI/snapshot.md#ah-feedback
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_cli_tags_and_searches_the_inbox() {
    let mut log = TestLog::new("tags");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let home = tempfile::tempdir().expect("home");
    stub_live_tools(home.path());
    let server = harness.rest_url.clone();

    let flash = create_task(&harness, "Flash the firmware\nmore").await;
    let release = create_task(&harness, "Cut the release\nmore").await;
    let bios = raise(&harness, &flash, "Which BIOS profile?", json!(["bios"])).await;
    let plain = raise(&harness, &flash, "Anything else?", json!([])).await;
    let gate = raise(&harness, &release, "Ship it?", json!(["release-gate"])).await;
    log.record(format!(
        "server {server} flash {}/{} release {}/{} bios {bios} plain {plain} gate {gate}",
        flash.id, flash.session, release.id, release.session
    ));

    // The whole inbox: the places every filtered listing must keep.
    let whole = listed(home.path(), &server, &[], &mut log);
    assert_eq!(
        requests(&whole),
        sorted(vec![bios.clone(), plain.clone(), gate.clone()])
    );
    let place = |request: &str| -> u64 {
        whole.iter().find(|(r, _, _)| r == request).map(|(_, _, p)| *p).expect("listed")
    };
    let item_of = |request: &str| -> String {
        whole
            .iter()
            .find(|(r, _, _)| r == request)
            .map(|(_, i, _)| i.clone())
            .expect("listed")
    };

    // `ah feedback tag`: set, then remove, then add; the text answer.
    let output = ah(
        home.path(),
        &server,
        &[
            "feedback",
            "tag",
            "--task",
            &flash.id,
            &bios,
            "--set",
            "bios",
            "--set",
            "lab",
            "--remove",
            "LAB",
            "--add",
            "sitting-at:workstation",
        ],
        &mut log,
    );
    assert!(output.status.success(), "ah feedback tag succeeds");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        format!("{bios}\t#bios #sitting-at:workstation")
    );
    // `ah feedback list --tag` keeps only the tagged request, its tags last.
    let output = ah(
        home.path(),
        &server,
        &["feedback", "list", "--task", &flash.id, "--tag", "BIOS"],
        &mut log,
    );
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "only the tagged request: {stdout}");
    assert!(lines[0].starts_with(&format!("{bios}\t")), "{stdout}");
    assert!(
        lines[0].ends_with("\t#bios #sitting-at:workstation"),
        "{stdout}"
    );

    // `ah inbox tag` by the inbox item's id: the session route.
    let output = ah(
        home.path(),
        &server,
        &[
            "--json",
            "inbox",
            "tag",
            &item_of(&plain),
            "--add",
            "bios",
            "--add",
            "followup",
        ],
        &mut log,
    );
    assert!(output.status.success(), "ah inbox tag succeeds");
    let answer: Value = serde_json::from_slice(&output.stdout).expect("JSON answer");
    assert_eq!(answer["id"].as_str(), Some(plain.as_str()));
    assert_eq!(answer["tags"], json!(["bios", "followup"]));
    assert_eq!(answer["sessionId"].as_str(), Some(flash.session.as_str()));

    // --tag: the two flash requests now carry `bios`, at their places.
    let rows = listed(home.path(), &server, &["--tag", "bios"], &mut log);
    assert_eq!(requests(&rows), sorted(vec![bios.clone(), plain.clone()]));
    for (request, _, position) in &rows {
        assert_eq!(
            *position,
            place(request),
            "{request} keeps its place in the whole inbox"
        );
    }
    // --search: every term must match; a bare term matches part of a tag.
    let rows = listed(
        home.path(),
        &server,
        &["--search", "sitting bios"],
        &mut log,
    );
    assert_eq!(requests(&rows), vec![bios.clone()]);
    let rows = listed(
        home.path(),
        &server,
        &["--search", "tag:release-gate"],
        &mut log,
    );
    assert_eq!(requests(&rows), vec![gate.clone()]);
    assert_eq!(rows[0].2, place(&gate));
    // --session by the session id, a whole token; combined with --tag.
    let rows = listed(
        home.path(),
        &server,
        &["--session", &release.session],
        &mut log,
    );
    assert_eq!(requests(&rows), vec![gate.clone()]);
    let rows = listed(
        home.path(),
        &server,
        &["--session", &flash.session, "--tag", "followup"],
        &mut log,
    );
    assert_eq!(requests(&rows), vec![plain.clone()]);
    // Part of the id is a bare term's match (`session:` matches whole tokens;
    // the shared case table holds the boundary cases).
    let prefix: String = release.session.chars().take(8).collect();
    let rows = listed(home.path(), &server, &["--search", &prefix], &mut log);
    assert_eq!(requests(&rows), vec![gate.clone()]);
    // Nothing matches: nothing listed.
    let rows = listed(home.path(), &server, &["--tag", "no-such-tag"], &mut log);
    assert!(rows.is_empty(), "{rows:?}");
    // The text rows end with the item's tags.
    let output = ah(
        home.path(),
        &server,
        &["inbox", "list", "--tag", "release-gate"],
        &mut log,
    );
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first = stdout.lines().next().expect("a row");
    assert!(first.ends_with("  #release-gate"), "{stdout}");

    // A call that changes nothing is refused before anything is sent, and
    // writes nothing.
    for args in [
        vec![
            "feedback",
            "tag",
            "--task",
            flash.id.as_str(),
            bios.as_str(),
        ],
        vec!["inbox", "tag", "no-such-item"],
    ] {
        let output = ah(home.path(), &server, &args, &mut log);
        assert!(!output.status.success(), "{args:?} is refused");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--add, --remove, --set or --clear"),
            "{args:?}: the refusal names the flags"
        );
    }
    // --set and --clear together are refused by the parser.
    let output = ah(
        home.path(),
        &server,
        &[
            "feedback", "tag", "--task", &flash.id, &bios, "--set", "x", "--clear",
        ],
        &mut log,
    );
    assert!(!output.status.success());
    let rows = listed(home.path(), &server, &["--tag", "bios"], &mut log);
    assert_eq!(
        requests(&rows),
        sorted(vec![bios.clone(), plain.clone()]),
        "nothing changed"
    );

    // `--clear` empties them; the item leaves the tag search.
    let output = ah(
        home.path(),
        &server,
        &["feedback", "tag", "--task", &flash.id, &bios, "--clear"],
        &mut log,
    );
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        format!("{bios}\t(no tags)")
    );
    let rows = listed(home.path(), &server, &["--tag", "bios"], &mut log);
    assert_eq!(requests(&rows), vec![plain.clone()]);

    // No command reached for tmux or a fleet tool.
    let calls = recorded_stub_calls(home.path());
    log.record(format!("stub calls: {calls:?}"));
    assert!(calls.is_empty(), "a command reached a live tool: {calls}");
}
