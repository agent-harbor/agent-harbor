// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private test server runs a scripted agent end to end (Note 743, finding
//! (1); `specs/REST-Service/API.md` § Create Task / Session, the proposed
//! amendment of 2026-12-01 on running a task unrestricted).
//!
//! The server is started the way a client's test harness starts one:
//! `ah server start --acp-uds … --task-manager-sock … --acp-agent-cmd true`
//! with `HOME` and every XDG root (`XDG_RUNTIME_DIR` included) inside a
//! private directory, so no user systemd bus is reachable. A task that names
//! no `sandbox` runs unrestricted (no `ah-sandbox-*.scope` unit, so it needs
//! no user bus), and an `in_place` working copy needs no FUSE mount.
//!
//! The agent is the real `mock-agent` replaying a scenario: it asks for
//! permission (an ACP `session/request_permission`) and finishes its turn once
//! answered. The session holds that gate as an `agent_question` (Note 757;
//! before the fix its ACP client approved it itself, Note 851 (b)), and the
//! test answers it through
//! `POST /api/v1/sessions/{id}/feedback/{request}/respond`, the way a client
//! does. (`mock-agent`'s free-form `agentQuestion` step does not block today,
//! Note 851 (a), so it is not part of this scenario.)
//!
//! # Mocks
//!
//! The agent only: `mock-agent` stands in for a vendor agent. The `ah`
//! binary, its daemon, the REST API, the executor and the ACP client are
//! real.
//!
//! Run: `cargo nextest run -p ah-cli --test isolated_server_drives_scripted_agent`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use private_daemon::PrivateDaemon;
use serde_json::{Value, json};

/// How long the daemon may take to advertise its REST port.
const READY_WITHIN: Duration = Duration::from_secs(60);
/// How long each stage of the session (a question, the end of its turn) may
/// take on a loaded host.
const STAGE_WITHIN: Duration = Duration::from_secs(120);

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    /// A log outside `root`, which is deleted when the test ends: the path
    /// a failure prints must still name a file.
    fn new(root: &Path) -> Self {
        let dir = std::env::temp_dir().join("ah-isolated-server-e2e");
        std::fs::create_dir_all(&dir).expect("log dir");
        let name = root.file_name().map_or_else(
            || std::process::id().to_string(),
            |name| name.to_string_lossy().trim_start_matches('.').to_string(),
        );
        Self {
            path: dir.join(format!("{name}.log")),
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The last lines of `path`, for a failure message.
fn tail(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=isolated",
            "-c",
            "user.email=isolated@example.test",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?}");
}

/// The scenario: a permission gate, then the turn ends.
const SCENARIO: &str = r#"name: isolated_server_questions
initialPrompt: 'Tidy the scratch file'
acp:
  capabilities:
    loadSession: true
timeline:
  - sessionStart:
      sessionId: 'isolated-001'
  - userInputs:
      - relativeTime: 0
        input: 'Tidy the scratch file'
        expectedResponse:
          sessionId: 'isolated-001'
          stopReason: end_turn
  - agentPermissionRequest:
      sessionId: 'isolated-001'
      title: 'Edit File'
      message: 'Edit scratch.txt?'
      options:
        - id: allow_once
          label: 'Allow once'
          kind: allow_once
        - id: reject_once
          label: 'Reject'
          kind: reject_once
      decision:
        outcome: selected
        optionId: allow_once
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Done.'
"#;

/// The REST port the namespace's daemon advertises in its pid file.
fn advertised_rest_port(daemon: &PrivateDaemon, server: &mut Child, stderr: &Path) -> u16 {
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        if let Ok(Some(record)) = read_pid_file_opt(&daemon.pid_file()) {
            if let Some(rest) = record.rest {
                return rest.port;
            }
        }
        if let Ok(Some(status)) = server.try_wait() {
            panic!(
                "ah server start exited ({status}) before advertising a REST port\n--- stderr ---\n{}\n--- daemon log ---\n{}",
                tail(stderr),
                tail(&daemon.log_file())
            );
        }
        assert!(
            Instant::now() < deadline,
            "no REST port within {READY_WITHIN:?}\n--- stderr ---\n{}",
            tail(stderr)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The session's events so far, oldest first.
async fn history(client: &reqwest::Client, base: &str, session: &str) -> Vec<Value> {
    let page: Value = client
        .get(format!(
            "{base}/api/v1/sessions/{session}/events/history?limit=500"
        ))
        .send()
        .await
        .expect("history")
        .json()
        .await
        .unwrap_or_default();
    let mut events = page["events"].as_array().cloned().unwrap_or_default();
    events.reverse();
    events
}

/// What the session did and what the server and daemon said, for a
/// failure: each event's type with its status or request, then the tails of
/// the server's stderr and the daemon's log.
async fn evidence(client: &reqwest::Client, base: &str, session: &str, logs: &[&Path]) -> String {
    let mut out = String::from("--- session events ---\n");
    for event in history(client, base, session).await {
        let detail = ["status", "request", "reason", "message"]
            .iter()
            .filter_map(|key| event[*key].as_str().map(|value| format!("{key}={value}")))
            .collect::<Vec<_>>()
            .join(" ");
        out.push_str(&format!(
            "{} {detail}\n",
            event["type"].as_str().unwrap_or("?")
        ));
    }
    for path in logs {
        out.push_str(&format!("--- {} ---\n{}\n", path.display(), tail(path)));
    }
    out
}

/// The `request` of the first `agent_question` event not in `answered`,
/// within [`STAGE_WITHIN`]. A session that ends first fails at once.
async fn next_question(
    client: &reqwest::Client,
    base: &str,
    session: &str,
    answered: &[String],
    log: &mut TestLog,
    logs: &[&Path],
) -> String {
    let deadline = Instant::now() + STAGE_WITHIN;
    loop {
        for event in history(client, base, session).await {
            if event["type"] == "agent_question" {
                let request = event["request"].as_str().unwrap_or_default().to_string();
                if !request.is_empty() && !answered.contains(&request) {
                    log.record(format!("question: {event}"));
                    return request;
                }
            }
        }
        let status = session_status(client, base, session).await;
        let ended = matches!(
            status.as_str(),
            "completed" | "paused" | "finished" | "failed" | "cancelled" | "interrupted"
        );
        if ended || Instant::now() >= deadline {
            let evidence = evidence(client, base, session, logs).await;
            log.record(evidence.clone());
            panic!(
                "no new question within {STAGE_WITHIN:?} (status {status}); log: {}\n{evidence}",
                log.path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn session_status(client: &reqwest::Client, base: &str, session: &str) -> String {
    let body: Value = client
        .get(format!("{base}/api/v1/sessions/{session}"))
        .send()
        .await
        .expect("session")
        .json()
        .await
        .unwrap_or_default();
    body["status"].as_str().unwrap_or_default().to_string()
}

/// A task with no `sandbox` and an `in_place` working copy, posted to a
/// server started as a client's harness starts it, runs the scripted agent:
/// its permission gate is held as an `agent_question` (not approved by the
/// server's ACP client), the answer through the session feedback route is
/// accepted and reaches the agent, and the turn ends without the session
/// failing. Vacuity guard: the question is required before any answer is
/// sent, so a session whose gate was approved silently fails here.
///
/// @tag ah-cli integration
/// @spec specs/REST-Service/API.md#create-task--session
#[tokio::test(flavor = "multi_thread")]
async fn a_private_test_server_runs_a_scripted_agent_through_its_questions() {
    let root_dir = tempfile::tempdir().expect("namespace root");
    // `AH_E2E_KEEP_ROOT=1` keeps the namespace (the server's, daemon's and
    // agent's logs) after the test, to look into a failure.
    let kept = std::env::var_os("AH_E2E_KEEP_ROOT").is_some_and(|v| v == "1");
    let root_dir = if kept {
        Err(root_dir.keep())
    } else {
        Ok(root_dir)
    };
    let root = match &root_dir {
        Ok(dir) => dir.path(),
        Err(path) => path.as_path(),
    };
    let mut log = TestLog::new(root);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "--quiet", "-b", "main"]);
    std::fs::write(repo.join("scratch.txt"), "scratch\n").expect("file");
    git(&repo, &["add", "scratch.txt"]);
    git(&repo, &["commit", "--quiet", "-m", "initial"]);
    let scenario = root.join("scenario.yaml");
    std::fs::write(&scenario, SCENARIO).expect("scenario");
    let ah = private_daemon::ah_binary();
    let mock_agent = ah.with_file_name("mock-agent");
    assert!(
        mock_agent.is_file(),
        "mock-agent must be built beside ah (cargo build -p mock-agent --bin mock-agent): {}",
        mock_agent.display()
    );

    let daemon = PrivateDaemon::new(root.join("ah-home"));
    let stderr = root.join("server.stderr");
    let mut command = Command::new(&ah);
    daemon.configure(&mut command);
    for (name, dir) in [
        ("HOME", "home"),
        ("XDG_RUNTIME_DIR", "run"),
        ("XDG_STATE_HOME", "xdg-state"),
        ("XDG_CONFIG_HOME", "xdg-config"),
        ("XDG_DATA_HOME", "xdg-data"),
        ("XDG_CACHE_HOME", "xdg-cache"),
    ] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("xdg dir");
        command.env(name, path);
    }
    command.env_remove("DBUS_SESSION_BUS_ADDRESS").env("AH_REST_HOST", "127.0.0.1");
    match std::env::var_os("AH_REST_PORT") {
        Some(port) => command.env("AH_REST_PORT", port),
        None => command.env("AH_REST_PORT", "0"),
    };
    let mut server = command
        .args(["server", "start", "--acp-uds"])
        .arg(root.join("acp.sock"))
        .arg("--task-manager-sock")
        .arg(root.join("tm.sock"))
        .args(["--acp-agent-cmd", "true"])
        .stderr(std::fs::File::create(&stderr).expect("stderr log"))
        .process_group(0)
        .spawn()
        .expect("spawn ah server start");
    let port = advertised_rest_port(&daemon, &mut server, &stderr);
    let base = format!("http://127.0.0.1:{port}");
    log.record(format!("server at {base}"));

    let client = reqwest::Client::new();
    let task = json!({
        "prompt": "Tidy the scratch file",
        "repo": {"mode": "none"},
        "runtime": {"type": "local"},
        "workspace_path": repo,
        "working_copy_mode": "in_place",
        "output": {"format": "text", "flavor": "native"},
        "agents": [{
            "type": "acp",
            "version": "test",
            "model": "",
            "count": 1,
            "acpStdioLaunchCommand": {
                "binary": mock_agent,
                "args": ["--disable-follower", "--scenario", scenario]
            }
        }]
    });
    let created = client
        .post(format!("{base}/api/v1/tasks"))
        .json(&task)
        .send()
        .await
        .expect("create task");
    let status = created.status();
    let created: Value = created.json().await.unwrap_or_default();
    log.record(format!("task: {status} {created}"));
    assert!(
        status.is_success(),
        "{status} {created}; log: {}",
        log.path.display()
    );
    let session = created["sessionIds"][0]
        .as_str()
        .or_else(|| created["session_ids"][0].as_str())
        .expect("a session id")
        .to_string();

    let mut answered = Vec::new();
    for answer in [json!({"confirm": true})] {
        let daemon_log = daemon.log_file();
        let logs = [stderr.as_path(), daemon_log.as_path()];
        let request = next_question(&client, &base, &session, &answered, &mut log, &logs).await;
        let response = client
            .post(format!(
                "{base}/api/v1/sessions/{session}/feedback/{request}/respond"
            ))
            .json(&json!({"response": answer}))
            .send()
            .await
            .expect("answer");
        let status = response.status();
        let body: Value = response.json().await.unwrap_or_default();
        log.record(format!("answer {request}: {status} {body}"));
        assert!(
            status.is_success(),
            "{status} {body}; log: {}",
            log.path.display()
        );
        assert_eq!(body["accepted"], true, "the answer was not taken: {body}");
        answered.push(request);
    }

    // The turn ends after the answer: a status that ends a turn (`paused`,
    // `completed`, `finished`) follows the question in the session's history.
    // The session's status may then settle on the supervision wait of a
    // one-turn launch that exits 0 without a completion proof
    // (`interrupted`; Agent Session Supervision SS-15), which is not a failed
    // turn.
    let daemon_log = daemon.log_file();
    let logs = [stderr.as_path(), daemon_log.as_path()];
    let deadline = Instant::now() + STAGE_WITHIN;
    let ended = loop {
        let events = history(&client, &base, &session).await;
        let mut turn_end = None;
        let mut failed = None;
        for event in events
            .iter()
            .skip_while(|event| event["type"] != "agent_question")
            .skip(1)
            .filter(|event| event["type"] == "status")
        {
            match event["status"].as_str() {
                Some(status @ ("paused" | "completed" | "finished")) => {
                    turn_end = Some(status.to_string());
                    break;
                }
                Some(status @ ("failed" | "cancelled")) => {
                    failed = Some(status.to_string());
                    break;
                }
                _ => {}
            }
        }
        if let Some(status) = turn_end {
            break status;
        }
        if failed.is_some() || Instant::now() >= deadline {
            let evidence = evidence(&client, &base, &session, &logs).await;
            log.record(evidence.clone());
            panic!(
                "the turn did not end after the answer within {STAGE_WITHIN:?} \
                 (ended as {failed:?}); log: {}\n{evidence}",
                log.path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let settled = session_status(&client, &base, &session).await;
    log.record(format!("turn ended: {ended}; session status: {settled}"));
    assert_ne!(
        settled,
        "failed",
        "the session failed after its turn ended; log: {}",
        log.path.display()
    );
    daemon.stop();
    let _ = server.kill();
    let _ = server.wait();
}
