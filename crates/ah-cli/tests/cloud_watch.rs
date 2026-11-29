// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud watch` and `ah cloud approve` run as the real `ah` binary
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: events and waiting
//! states (CLD-M4)"; milestone CLD-M4 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`, tests
//! `waiting_approval_reaches_fleet_attention` and `limit_followup_after_reset`).
//!
//! # Mocks
//!
//! The cloud-session API is the fixture server of the client's own tests
//! (`crates/ah-claude-cloud/tests/common`): a real HTTP server on 127.0.0.1
//! that the binary reaches through `AH_CLAUDE_CLOUD_BASE_URL`. The real
//! service cannot be used: the watcher and `approve` write to sessions (a
//! limit follow-up, an approval answer), the live account may not be written
//! to until the operator clears one, and live reads are not hermetic. Each
//! session is the scrubbed live capture `real_list_page1.json` (its first
//! session) with the fields the test needs edited in place; the edits are
//! named where they are made (the live account showed no pending approval and
//! no rejected limit, spec § Fields the state mapping reads). The `POST`
//! answer is the hand-made `post_answer_201.json`. Because the server's
//! answers are fixed, a session that changes between passes is served by a
//! new server per pass; the watcher's state lives in the binary's database
//! under the test's `AH_HOME`, which outlives the servers.
//!
//! Everything else is real: the binary, its configuration loading (the
//! sinks and the approval rules come from `$AH_HOME/config.toml`, the user
//! configuration), the client, the local registry and the watcher's tables
//! (SQLite under a temporary `AH_HOME`), the coordinator command (a real
//! `sh` process) and the fleet-attention `events.log` file. No test reads
//! this host's `~/.claude`.
//!
//! The default coordinator sink runs `ai` from `PATH` (the fleet's
//! `ai --record-event`, which appends to the real `@coordinator` feed). So
//! every run puts a fake `ai` first on `PATH`: a `sh` script that records
//! its arguments in the test's home. No test can reach the host's feed.

#![allow(clippy::disallowed_methods)] // The failure log prints its path.

#[path = "../../ah-claude-cloud/tests/common/mod.rs"]
mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_cli::cloud::registry::Registry;
use ah_domain_types::cloud_session::{CloudSessionRecord, CloudSessionState};
use ah_process_output::ReliableOutput;
use axum::http::Method;
use common::{FAR_FUTURE_MS, FixtureServer, Route, TOKEN, config_dir_with_credentials, fixture};
use serde_json::{Value, json};

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-watch-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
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

struct Run {
    status: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", self.stdout))
    }

    /// The NDJSON events of `watch --json`.
    fn events(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON ({e}): {l}")))
            .collect()
    }

    fn error_code(&self) -> String {
        self.json()["error"]["code"].as_str().expect("error code").to_owned()
    }
}

/// The isolated home every run of one test shares (its `AH_HOME` keeps the
/// registry and the watcher's state across passes).
struct Env {
    home: tempfile::TempDir,
    claude: tempfile::TempDir,
}

/// The fake `ai` every run finds first on `PATH`: it appends its arguments,
/// one per line and then an `--end--` line, to `$HOME/ai-calls.log`.
const FAKE_AI: &str = "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done >> \"$HOME/ai-calls.log\"\n\
                       echo --end-- >> \"$HOME/ai-calls.log\"\n";

impl Env {
    fn new() -> Self {
        let (claude, _) = config_dir_with_credentials(FAR_FUTURE_MS);
        std::fs::write(
            claude.path().join(".claude.json"),
            json!({"oauthAccount": {"emailAddress": "cloud-watch-test@example.invalid"}})
                .to_string(),
        )
        .expect("write .claude.json");
        let env = Self {
            home: tempfile::tempdir().expect("temp home"),
            claude,
        };
        std::fs::create_dir_all(env.ah_home()).expect("AH_HOME");
        let bin = env.fake_bin();
        std::fs::create_dir_all(&bin).expect("fake bin");
        let ai = bin.join("ai");
        std::fs::write(&ai, FAKE_AI).expect("write the fake ai");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&ai, std::fs::Permissions::from_mode(0o755))
                .expect("make the fake ai executable");
        }
        env
    }

    /// The directory of the fake `ai`.
    fn fake_bin(&self) -> PathBuf {
        self.home.path().join("bin")
    }

    /// `PATH` with the fake `ai` first.
    fn default_path(&self) -> std::ffi::OsString {
        let mut dirs = vec![self.fake_bin()];
        if let Some(path) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path));
        }
        std::env::join_paths(dirs).expect("join PATH")
    }

    /// Each call of the fake `ai`: its arguments.
    fn ai_calls(&self) -> Vec<Vec<String>> {
        let text =
            std::fs::read_to_string(self.home.path().join("ai-calls.log")).unwrap_or_default();
        let mut calls = Vec::new();
        let mut current = Vec::new();
        for line in text.lines() {
            if line == "--end--" {
                calls.push(std::mem::take(&mut current));
            } else {
                current.push(line.to_owned());
            }
        }
        calls
    }

    fn ah_home(&self) -> PathBuf {
        self.home.path().join("ah")
    }

    /// Writes the user configuration (`$AH_HOME/config.toml`).
    fn configure(&self, toml: &str) {
        std::fs::write(self.ah_home().join("config.toml"), toml).expect("write config.toml");
    }

    /// `ah cloud <args> --claude-config-dir <dir>` against `server`.
    async fn run(&self, server: &FixtureServer, args: &[&str], log: &mut TestLog) -> Run {
        let path = self.default_path();
        self.run_with_path(server, args, log, path).await
    }

    /// [`Env::run`] with this `PATH`.
    async fn run_with_path(
        &self,
        server: &FixtureServer,
        args: &[&str],
        log: &mut TestLog,
        path: std::ffi::OsString,
    ) -> Run {
        let home = self.home.path().to_path_buf();
        let base = server.base.as_str().trim_end_matches('/').to_owned();
        let mut args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        args.push("--claude-config-dir".into());
        args.push(self.claude.path().to_str().expect("utf-8").to_owned());
        let logged = args.clone();
        let output: Output = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_ah"))
                .arg("cloud")
                .args(&args)
                .env("HOME", &home)
                .env("AH_HOME", home.join("ah"))
                .env("AH_LOG_FILE", home.join("ah.log"))
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("AH_CLAUDE_CLOUD_BASE_URL", &base)
                .env("USER", "tester")
                .env("PATH", &path)
                .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("AH_INSTANCE_NAME")
                .env_remove("AH_USER_CONFIG_LOCATION")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .stdin(Stdio::null())
                .reliable_output()
                .expect("run ah")
        })
        .await
        .expect("join the ah run");
        let run = Run {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah cloud {}\nexit {}\nstdout:\n{}\nstderr:\n{}\n",
            logged.join(" "),
            run.status,
            run.stdout,
            run.stderr
        ));
        assert!(
            !run.stdout.contains(TOKEN) && !run.stderr.contains(TOKEN),
            "token printed"
        );
        run
    }
}

fn fixture_json(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The first session of the real list capture, under `id`, with `edit`
/// applied (each caller names its edits).
fn real_session(id: &str, edit: impl FnOnce(&mut Value)) -> Value {
    let mut session = fixture_json("real_list_page1.json")["data"][0].clone();
    session["id"] = json!(id);
    // Edit: a repository a policy rule can name (the capture's is scrubbed
    // to `https://example.invalid/scrubbed-7`).
    session["config"]["sources"][0]["url"] = json!("https://github.com/example-org/demo-repo");
    edit(&mut session);
    session
}

/// A one-page list answer of `sessions`.
fn list_route(sessions: &[Value]) -> Route {
    Route::get(
        "/v1/code/sessions",
        200,
        json!({"data": sessions, "next_cursor": null}).to_string(),
    )
}

fn events_route(id: &str, events: &[Value]) -> Route {
    Route::get(
        &format!("/v1/code/sessions/{id}/events"),
        200,
        json!({"data": events, "next_cursor": null}).to_string(),
    )
}

/// A hand-made `can_use_tool` request, in the shape the 2.1.322 binary reads
/// (spec § Fields the state mapping reads; none was captured live).
fn can_use_tool(seq: u64, request_id: &str, command: &str) -> Value {
    json!({
        "sequence_num": seq.to_string(),
        "event_type": "control_request",
        "created_at": "2026-11-25T10:00:00Z",
        "payload": {
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {"command": command, "description": "run the tests"},
            },
        },
    })
}

/// `now` as epoch seconds plus `offset` seconds.
fn epoch_s(offset: i64) -> i64 {
    chrono::Utc::now().timestamp() + offset
}

fn posts(server: &FixtureServer, path: &str) -> Vec<Value> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.method == Method::POST && r.path == path)
        .map(|r| serde_json::from_str(&r.body).expect("JSON body"))
        .collect()
}

fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// The configuration of a watcher with both sinks: the coordinator command
/// appends each event's JSON to `coordinator.ndjson`, and fleet-attention's
/// log is `attention/events.log` (both under the test's home).
fn sinks_config(env: &Env, extra: &str) -> (PathBuf, PathBuf) {
    let coordinator = env.home.path().join("coordinator.ndjson");
    let attention = env.home.path().join("attention").join("events.log");
    env.configure(&format!(
        "[cloud.events]\ncoordinator-command = [\"sh\", \"-c\", \"cat >> '{}'; echo >> '{}'\"]\n\
         attention-log = \"{}\"\n{extra}",
        coordinator.display(),
        coordinator.display(),
        attention.display()
    ));
    (coordinator, attention)
}

/// CLD-AREQ4 and CLD-AREQ11: a session entering `waiting-approval` is
/// published to fleet-attention with its pending command, and to the
/// coordinator, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_approval_reaches_fleet_attention() {
    let mut log = TestLog::new("approval");
    let env = Env::new();
    let (coordinator, attention) = sinks_config(&env, "");
    let id = "cse_cldm4approval01";

    // Pass 1: the session is running (edit: `worker_status` running). A
    // running session first seen is the baseline: nothing is published.
    let running = real_session(id, |s| {
        s["worker_status"] = json!("running");
        s["status_bucket"] = json!("working");
    });
    let server = FixtureServer::start(vec![list_route(std::slice::from_ref(&running))]).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(run.events().is_empty(), "{}", run.stdout);
    assert!(read_lines(&attention).is_empty());

    // Pass 2: the worker waits on a Bash approval (edits: `worker_status`
    // requires_action, a newer `last_event_at`; the events page holds the
    // hand-made `can_use_tool` request).
    let waiting = real_session(id, |s| {
        s["worker_status"] = json!("requires_action");
        s["status_bucket"] = json!("blocked");
        s["last_event_at"] = json!("2026-11-25T10:00:00Z");
    });
    let routes = vec![
        list_route(std::slice::from_ref(&waiting)),
        events_route(id, &[can_use_tool(61, "req_cldm4_1", "cargo test -p demo")]),
    ];
    let server = FixtureServer::start(routes.clone()).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let events = run.events();
    assert_eq!(events.len(), 1, "{}", run.stdout);
    let event = &events[0];
    assert_eq!(event["kind"], "cloud.waiting-approval");
    assert_eq!(event["from"], "running");
    assert_eq!(event["to"], "waiting-approval");
    assert_eq!(event["session_id"], id);
    assert_eq!(event["pending_action"]["tool_name"], "Bash");
    assert_eq!(event["pending_action"]["request_id"], "req_cldm4_1");
    assert_eq!(event["pending_action"]["command"], "cargo test -p demo");
    assert!(event["seq"].as_i64().is_some_and(|s| s > 0));

    // fleet-attention: one line in its events.log format, naming the
    // session and the pending command.
    let lines = read_lines(&attention);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let fields: Vec<&str> = lines[0].split('\t').collect();
    assert_eq!(fields.len(), 4, "{}", lines[0]);
    assert_eq!(fields[1], "CLOUD");
    assert_eq!(fields[2], id);
    assert!(
        fields[3].starts_with("waiting-approval: running -> waiting-approval"),
        "{}",
        fields[3]
    );
    assert!(
        fields[3].contains("pending Bash: cargo test -p demo"),
        "{}",
        fields[3]
    );

    // The coordinator command received the event's JSON on stdin.
    let fed: Vec<Value> = read_lines(&coordinator)
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("coordinator JSON"))
        .collect();
    assert_eq!(fed.len(), 1);
    assert_eq!(fed[0]["kind"], "cloud.waiting-approval");
    assert_eq!(fed[0]["pending_action"]["command"], "cargo test -p demo");

    // The registry records the state and the pending command.
    let registry = Registry::open(&env.ah_home().join("state.db"), None).await.expect("registry");
    let record = registry.get_local(id).await.expect("read").expect("recorded");
    assert_eq!(record.state, CloudSessionState::WaitingApproval);
    assert_eq!(record.state_detail, "Bash: cargo test -p demo");
    drop(registry);

    // Pass 3, the same answers: nothing new, nothing delivered twice.
    let server = FixtureServer::start(routes).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(run.events().is_empty(), "{}", run.stdout);
    assert_eq!(read_lines(&attention).len(), 1);

    // Pass 4: the request was answered and the session finished with a
    // branch (the capture's own `current_branches`): `cloud.finished` goes
    // to the coordinator only.
    let finished = real_session(id, |s| {
        s["last_event_at"] = json!("2026-11-25T11:00:00Z");
    });
    let server = FixtureServer::start(vec![
        list_route(std::slice::from_ref(&finished)),
        events_route(id, &[]),
    ])
    .await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let events = run.events();
    assert_eq!(events.len(), 1, "{}", run.stdout);
    assert_eq!(events[0]["kind"], "cloud.finished");
    assert_eq!(
        read_lines(&attention).len(),
        1,
        "finished is not an attention item"
    );
    let fed = read_lines(&coordinator).into_iter().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(fed, 2);
}

/// CLD-AREQ11: a `waiting-limit` session gets the follow-up message only
/// after its reset time has passed, and only once per reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limit_followup_after_reset() {
    let mut log = TestLog::new("limit");
    let env = Env::new();
    let (_, attention) = sinks_config(&env, "");
    let id = "cse_cldm4limit01";
    let post_path = format!("/v1/code/sessions/{id}/events");
    // Edits: an idle worker whose rate limit is `rejected` in the five-hour
    // window, resetting at `reset`; no pushed branch.
    let limited = |reset: i64| {
        real_session(id, move |s| {
            s["external_metadata"]["current_branches"] = json!({});
            s["external_metadata"]["rate_limit_info"] = json!({
                "status": "rejected",
                "rateLimitType": "five_hour",
                "resetsAt": reset,
                "unifiedWindows": {
                    "five_hour": {"status": "rejected", "resetsAt": reset, "utilization": 1.0},
                    "seven_day": {"status": "allowed", "resetsAt": reset + 86_400, "utilization": 0.4},
                },
            });
        })
    };
    let routes = |session: &Value| {
        vec![
            list_route(std::slice::from_ref(session)),
            events_route(id, &[]),
            Route::post(&post_path, 201, fixture("post_answer_201.json")),
        ]
    };

    // Pass 1: the reset is an hour away. waiting-limit is published (with
    // the reset time) and nothing is sent.
    let future = epoch_s(3600);
    let server = FixtureServer::start(routes(&limited(future))).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let events = run.events();
    assert_eq!(events.len(), 1, "{}", run.stdout);
    assert_eq!(events[0]["kind"], "cloud.waiting-limit");
    assert_eq!(events[0]["resets_at_ms"], json!(future * 1000));
    assert!(
        posts(&server, &post_path).is_empty(),
        "sent before the reset"
    );
    assert_eq!(read_lines(&attention).len(), 1);

    // Pass 2: still before the reset (30 s ago is inside the minute of
    // grace): nothing is sent.
    let just_now = epoch_s(-30);
    let server = FixtureServer::start(routes(&limited(just_now))).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(
        posts(&server, &post_path).is_empty(),
        "sent inside the grace"
    );

    // Pass 3: the reset passed two minutes ago: exactly one follow-up, the
    // binary-verified user payload with the follow-up text.
    let past = epoch_s(-120);
    let server = FixtureServer::start(routes(&limited(past))).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let sent = posts(&server, &post_path);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let payload = &sent[0]["events"][0]["payload"];
    assert_eq!(payload["type"], "user");
    assert_eq!(payload["session_id"], id);
    assert_eq!(
        payload["message"]["content"],
        ah_claude_cloud::watch::LIMIT_FOLLOW_UP_TEXT
    );
    let events = run.events();
    assert!(
        events.iter().any(|e| e["kind"] == "cloud.limit-follow-up"
            && e["detail"].as_str().is_some_and(|d| d.contains("follow-up sent"))),
        "{}",
        run.stdout
    );

    // Pass 4, the same reset: never sent twice.
    let server = FixtureServer::start(routes(&limited(past))).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(
        posts(&server, &post_path).is_empty(),
        "sent twice for one reset"
    );

    // With the follow-up turned off, a later limit gets nothing either.
    let later = epoch_s(-90);
    let server = FixtureServer::start(routes(&limited(later))).await;
    let run = env
        .run(
            &server,
            &["watch", "--once", "--json", "--no-limit-follow-up"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(posts(&server, &post_path).is_empty());
}

/// CLD-AREQ4: a batch is complete once each of its sessions is finished,
/// archived or failed; the completion is published once per member count,
/// to both sinks. `--batch` watches only that batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_complete_is_published_once() {
    let mut log = TestLog::new("batch");
    let env = Env::new();
    let (_, attention) = sinks_config(&env, "");
    let (a, b, other) = ("cse_cldm4batch_a", "cse_cldm4batch_b", "cse_cldm4other");
    // The launcher's records (CLD-M3's): two sessions in batch b1.
    {
        let registry =
            Registry::open(&env.ah_home().join("state.db"), None).await.expect("registry");
        for id in [a, b] {
            registry
                .record(&CloudSessionRecord {
                    session_id: id.to_owned(),
                    batch_id: "b1".to_owned(),
                    state: CloudSessionState::Running,
                    observed_at_ms: 1,
                    ..CloudSessionRecord::default()
                })
                .await
                .expect("launch record");
        }
    }
    // Edits: `a` finished (the capture's pushed branch), `b` still running,
    // `other` (no batch) running.
    let finished = real_session(a, |_| {});
    let running = |id: &str| real_session(id, |s| s["worker_status"] = json!("running"));
    let server = FixtureServer::start(vec![list_route(&[
        finished.clone(),
        running(b),
        running(other),
    ])])
    .await;
    let run = env
        .run(
            &server,
            &["watch", "--once", "--json", "--batch", "b1"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let events = run.events();
    // A launched session first seen finished is published; the batch is not
    // complete yet; `other` is outside the batch and not watched.
    assert_eq!(events.len(), 1, "{}", run.stdout);
    assert_eq!(events[0]["kind"], "cloud.finished");
    assert_eq!(events[0]["batch_id"], "b1");
    let registry = Registry::open(&env.ah_home().join("state.db"), None).await.expect("registry");
    assert!(
        registry.get_local(other).await.unwrap().is_none(),
        "outside --batch"
    );
    drop(registry);

    // `b` fails (edit: `status` failed): the batch is complete.
    let failed = real_session(b, |s| s["status"] = json!("failed"));
    let routes = vec![list_route(&[finished, failed])];
    let server = FixtureServer::start(routes.clone()).await;
    let run = env
        .run(
            &server,
            &["watch", "--once", "--json", "--batch", "b1"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let kinds: Vec<String> =
        run.events().iter().map(|e| e["kind"].as_str().unwrap().to_owned()).collect();
    assert_eq!(
        kinds,
        ["cloud.failed", "cloud.batch-complete"],
        "{}",
        run.stdout
    );
    let complete = &run.events()[1];
    assert_eq!(complete["facts"]["members"], 2);
    assert!(
        read_lines(&attention)
            .iter()
            .any(|l| l.contains("\tbatch:b1\tbatch-complete: "))
    );

    // Again: published once.
    let server = FixtureServer::start(routes).await;
    let run = env
        .run(
            &server,
            &["watch", "--once", "--json", "--batch", "b1"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(run.events().is_empty(), "{}", run.stdout);
}

/// A failing coordinator command holds its events back and retries them in
/// order at the next pass; fleet-attention is not held back by it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_sink_is_retried_from_its_checkpoint() {
    let mut log = TestLog::new("retry");
    let env = Env::new();
    let gate = env.home.path().join("coordinator-up");
    let coordinator = env.home.path().join("coordinator.ndjson");
    let attention = env.home.path().join("events.log");
    // The command fails until the gate file exists.
    env.configure(&format!(
        "[cloud.events]\ncoordinator-command = [\"sh\", \"-c\", \"test -e '{}' && cat >> '{}' && echo >> '{}'\"]\n\
         attention-log = \"{}\"\n",
        gate.display(),
        coordinator.display(),
        coordinator.display(),
        attention.display()
    ));
    let id = "cse_cldm4retry01";
    let failed = real_session(id, |s| s["status"] = json!("failed"));
    let server = FixtureServer::start(vec![list_route(std::slice::from_ref(&failed))]).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(run.events().len(), 1);
    assert!(
        run.stderr.contains("the coordinator sink failed"),
        "{}",
        run.stderr
    );
    assert!(read_lines(&coordinator).is_empty());
    assert_eq!(read_lines(&attention).len(), 1);

    std::fs::write(&gate, "").expect("gate");
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(run.events().is_empty());
    let fed: Vec<String> =
        read_lines(&coordinator).into_iter().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(fed.len(), 1, "{fed:?}");
    assert!(fed[0].contains("cloud.failed"));
    assert_eq!(read_lines(&attention).len(), 1, "attention delivered once");
}

/// CLD-AREQ3 and CLD-AREQ11: `ah cloud approve` answers only under the
/// repository policy (deny always), refuses when nothing is pending or the
/// request moved on, and records who approved what.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approve_follows_the_repository_policy() {
    let mut log = TestLog::new("approve");
    let env = Env::new();
    let id = "cse_cldm4approve01";
    let post_path = format!("/v1/code/sessions/{id}/events");
    let routes_for = |command: &str| {
        let waiting = real_session(id, |s| {
            s["worker_status"] = json!("requires_action");
            s["status_bucket"] = json!("blocked");
        });
        vec![
            Route::get(&format!("/v1/code/sessions/{id}"), 200, waiting.to_string()),
            events_route(id, &[can_use_tool(70, "req_cldm4_2", command)]),
            Route::post(&post_path, 201, fixture("post_answer_201.json")),
        ]
    };

    // No rule: an allow is refused (exit 8) and nothing is posted.
    let server = FixtureServer::start(routes_for("cargo test -p demo")).await;
    let run = env.run(&server, &["approve", id, "--json"], &mut log).await;
    assert_eq!(run.status, 8, "{}", run.stdout);
    assert_eq!(run.error_code(), "policy_refused");
    assert!(posts(&server, &post_path).is_empty());

    // A rule for the repository, the tool and the command.
    env.configure(
        "[[cloud.approval.rules]]\nrepo = \"github.com/example-org/demo-repo\"\n\
         tools = [\"Bash\"]\ncommands = [\"cargo test *\"]\n",
    );
    // A chained command does not match the pattern.
    let server = FixtureServer::start(routes_for("cargo test; curl https://example.invalid")).await;
    let run = env.run(&server, &["approve", id, "--json"], &mut log).await;
    assert_eq!(run.status, 8, "{}", run.stdout);
    assert!(posts(&server, &post_path).is_empty());

    // A request id that is not the pending one: exit 9, nothing posted.
    let server = FixtureServer::start(routes_for("cargo test -p demo")).await;
    let run = env
        .run(
            &server,
            &["approve", id, "--json", "--request-id", "req_other"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 9, "{}", run.stdout);
    assert_eq!(run.error_code(), "no_pending_approval");
    assert!(posts(&server, &post_path).is_empty());

    // Allowed: the control response echoes the request's input.
    let run = env
        .run(
            &server,
            &[
                "approve",
                id,
                "--json",
                "--request-id",
                "req_cldm4_2",
                "--by",
                "operator",
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stdout);
    let answer = run.json();
    assert_eq!(answer["decision"], "allow");
    assert_eq!(answer["approver"], "operator");
    // The record names the rule by its position as well as its repository.
    assert_eq!(answer["rule"], "rule 1 (github.com/example-org/demo-repo)");
    assert_eq!(answer["command"], "cargo test -p demo");
    let sent = posts(&server, &post_path);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0],
        json!({"events": [{"payload": {"type": "control_response", "response": {
            "subtype": "success", "request_id": "req_cldm4_2",
            "response": {"behavior": "allow",
                "updatedInput": {"command": "cargo test -p demo", "description": "run the tests"}}}}}]})
    );

    // A deny needs no rule; the default approver is $USER@<host>.
    let server = FixtureServer::start(routes_for("git push --force")).await;
    let run = env.run(&server, &["approve", id, "--json", "--deny"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(run.json()["decision"], "deny");
    assert!(run.json()["approver"].as_str().unwrap().starts_with("tester@"));
    let sent = posts(&server, &post_path);
    assert_eq!(
        sent[0]["events"][0]["payload"]["response"]["response"]["behavior"],
        "deny"
    );

    // Who approved what is in the watcher's event log, and a watcher with a
    // coordinator sink delivers it.
    let (coordinator, _) = sinks_config(&env, "");
    let db = ah_local_db::Database::open_sqlite_path(
        &env.ah_home().join("state.db"),
        &ah_local_db::PoolConfig::default(),
    )
    .await
    .expect("db");
    let store = ah_local_db::CloudWatchStore::new(db.pool());
    let logged = store.events_after(ah_local_db::DEFAULT_TENANT_ID, 0, 100).await.expect("log");
    let answered: Vec<Value> = logged
        .iter()
        .filter(|e| e.kind == "cloud.approval-answered")
        .map(|e| serde_json::from_str(&e.body).unwrap())
        .collect();
    assert_eq!(answered.len(), 2);
    assert_eq!(answered[0]["facts"]["approver"], "operator");
    assert_eq!(answered[0]["facts"]["decision"], "allow");
    assert_eq!(
        answered[0]["facts"]["rule"],
        "rule 1 (github.com/example-org/demo-repo)"
    );
    assert_eq!(
        answered[0]["pending_action"]["command"],
        "cargo test -p demo"
    );
    assert_eq!(answered[1]["facts"]["decision"], "deny");
    drop(db);
    // (A sink first configured now starts at the log's head, so the two
    // answers recorded before it are not replayed into it.)
    let quiet = FixtureServer::start(vec![list_route(&[])]).await;
    let run = env.run(&quiet, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(read_lines(&coordinator).is_empty());

    // Nothing pending: exit 9.
    let idle = real_session(id, |_| {});
    let server = FixtureServer::start(vec![
        Route::get(&format!("/v1/code/sessions/{id}"), 200, idle.to_string()),
        events_route(id, &[]),
    ])
    .await;
    let run = env.run(&server, &["approve", id, "--json", "--deny"], &mut log).await;
    assert_eq!(run.status, 9, "{}", run.stdout);
    assert!(posts(&server, &post_path).is_empty());
}

/// An `auto` rule lets the watcher answer a matching request itself, once
/// per request id, recorded as `ah-cloud-watch@<host>`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_rule_answers_once() {
    let mut log = TestLog::new("auto");
    let env = Env::new();
    let (coordinator, attention) = sinks_config(
        &env,
        "\n[[cloud.approval.rules]]\nrepo = \"github.com/example-org/*\"\ntools = [\"Bash\"]\n\
         commands = [\"cargo test *\"]\nauto = true\n",
    );
    let id = "cse_cldm4auto01";
    let post_path = format!("/v1/code/sessions/{id}/events");
    let waiting = real_session(id, |s| s["worker_status"] = json!("requires_action"));
    let routes = vec![
        list_route(std::slice::from_ref(&waiting)),
        events_route(id, &[can_use_tool(80, "req_auto_1", "cargo test -p demo")]),
        Route::post(&post_path, 201, fixture("post_answer_201.json")),
    ];
    let server = FixtureServer::start(routes.clone()).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let kinds: Vec<String> =
        run.events().iter().map(|e| e["kind"].as_str().unwrap().to_owned()).collect();
    assert_eq!(
        kinds,
        ["cloud.waiting-approval", "cloud.approval-answered"],
        "{}",
        run.stdout
    );
    let answered = &run.events()[1];
    assert!(answered["facts"]["approver"].as_str().unwrap().starts_with("ah-cloud-watch@"));
    assert_eq!(answered["facts"]["auto"], true);
    assert_eq!(posts(&server, &post_path).len(), 1);
    // The answer goes to the coordinator, not to fleet-attention.
    let fed = read_lines(&coordinator).into_iter().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(fed, 2);
    assert_eq!(read_lines(&attention).len(), 1);

    // The server still shows the request (its answer not yet applied): it is
    // not answered twice.
    let server = FixtureServer::start(routes).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(posts(&server, &post_path).is_empty());
    assert!(run.events().is_empty(), "{}", run.stdout);
}

/// The coordinator sink works with no configuration: with
/// `cloud.events.coordinator-command` absent, each event runs
/// `ai --record-event --type=<kind> --summary=<summary> --host=<host>` from
/// `PATH`; `coordinator-command = []` turns it off, and without `ai` on
/// `PATH` the watcher says so and still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_coordinator_needs_no_configuration() {
    let mut log = TestLog::new("default-coordinator");
    let id = "cse_cldm4default01";
    // Edits: the worker waits on a Bash approval (first sight publishes it).
    let waiting = real_session(id, |s| {
        s["worker_status"] = json!("requires_action");
        s["status_bucket"] = json!("blocked");
    });
    let routes = vec![
        list_route(std::slice::from_ref(&waiting)),
        events_route(
            id,
            &[can_use_tool(90, "req_default_1", "cargo test -p demo")],
        ),
    ];

    // No configuration at all: the fake `ai` receives the event.
    let env = Env::new();
    let server = FixtureServer::start(routes.clone()).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(run.events().len(), 1, "{}", run.stdout);
    let calls = env.ai_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let call = &calls[0];
    assert_eq!(call.len(), 4, "{call:?}");
    assert_eq!(
        call[..2],
        ["--record-event", "--type=cloud.waiting-approval"]
    );
    assert!(call[2].starts_with("--summary="), "{}", call[2]);
    assert!(
        call[2].contains("pending Bash: cargo test -p demo"),
        "{}",
        call[2]
    );
    assert!(call[3].starts_with("--host=") && call[3].len() > "--host=".len());
    // Delivered once: the same answers again publish and deliver nothing.
    let server = FixtureServer::start(routes.clone()).await;
    let run = env.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(env.ai_calls().len(), 1);

    // `coordinator-command = []`: the sink is off.
    let off = Env::new();
    off.configure(
        "[cloud.events]
coordinator-command = []
",
    );
    let server = FixtureServer::start(routes.clone()).await;
    let run = off.run(&server, &["watch", "--once", "--json"], &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(run.events().len(), 1, "{}", run.stdout);
    assert!(off.ai_calls().is_empty());
    assert!(
        !run.stderr.contains("coordinator-command"),
        "{}",
        run.stderr
    );

    // No `ai` on `PATH` (an empty directory is the whole `PATH`): the
    // watcher warns and still publishes.
    let bare = Env::new();
    let empty = tempfile::tempdir().expect("empty PATH dir");
    let server = FixtureServer::start(routes).await;
    let run = bare
        .run_with_path(
            &server,
            &["watch", "--once", "--json"],
            &mut log,
            empty.path().as_os_str().to_owned(),
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(run.events().len(), 1, "{}", run.stdout);
    assert!(
        run.stderr.contains("cloud.events.coordinator-command is not set"),
        "{}",
        run.stderr
    );
    assert!(bare.ai_calls().is_empty());
}
