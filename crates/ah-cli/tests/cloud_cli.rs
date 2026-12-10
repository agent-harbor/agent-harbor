// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud list|status|log|send` run as the real `ah` binary
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Commands (`list`,
//! `status`, `log`, `send`)", the exit-code table and the JSON error form;
//! milestone CLD-M2 of `milestones/2026-11-19-Cloud-Sessions.milestones.org`,
//! test `cloud_cli_json_outputs`).
//!
//! # Mocks
//!
//! The cloud-session API is served by the fixture server of the client's own
//! tests (`crates/ah-claude-cloud/tests/common`), a real HTTP server bound to
//! 127.0.0.1 on an ephemeral port that the binary reaches through
//! `AH_CLAUDE_CLOUD_BASE_URL`. The real service cannot be used: the live
//! account may not be written to (`send` would queue a real message), its
//! login must not be used or refreshed from a test host, and live reads are
//! not hermetic. The answers are the scrubbed live captures of 2026-11-23
//! (`real_*.json`) where they fit, and the hand-made fixtures for what the
//! live account did not show (an archived session, the `POST` answer, a 404).
//! Everything else is real: the binary, its configuration loading, the
//! client, and the local registry (a SQLite file under a temporary
//! `AH_HOME`). The credentials file is invented and lives in a temporary
//! Claude config dir; no test reads this host's `~/.claude`.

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
use serde_json::Value;

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-cli-{name}-{}.log", std::process::id()));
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

/// One run of `ah cloud …`.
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

    /// The `{"error": {"code", "message"}}` answer's code.
    fn error_code(&self) -> String {
        let v = self.json();
        let error = v.get("error").unwrap_or_else(|| panic!("no error object: {v}"));
        assert!(
            error["message"].as_str().is_some_and(|m| !m.is_empty()),
            "{v}"
        );
        error["code"].as_str().expect("error code").to_owned()
    }
}

/// The isolated environment of every run.
struct Env {
    home: tempfile::TempDir,
    base: String,
}

impl Env {
    fn ah_home(&self) -> PathBuf {
        self.home.path().join("ah")
    }

    /// `ah cloud <args>`, with `stdin` as its input.
    async fn run(&self, args: &[&str], stdin: Option<&str>, log: &mut TestLog) -> Run {
        let home = self.home.path().to_path_buf();
        let base = self.base.clone();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let input = stdin.map(str::to_owned);
        let logged = args.clone();
        let output: Output = tokio::task::spawn_blocking(move || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
            command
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
                .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("AH_INSTANCE_NAME")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE");
            match input {
                Some(text) => {
                    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
                    let mut child = command.spawn().expect("spawn ah");
                    child.stdin.take().expect("stdin").write_all(text.as_bytes()).expect("stdin");
                    ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(child)
                        .expect("wait for ah")
                }
                None => command.stdin(Stdio::null()).reliable_output().expect("run ah"),
            }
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
        // The access token never appears in any output.
        assert!(
            !run.stdout.contains(TOKEN) && !run.stderr.contains(TOKEN),
            "token printed"
        );
        run
    }
}

/// A fixture's JSON.
fn fixture_json(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Routes answering `pages` at `path`, each page after the first at the
/// cursor the page before it named.
fn chain(path: &str, pages: &[Value], routes: &mut Vec<Route>) {
    let mut cursor: Option<String> = None;
    for page in pages {
        let route = Route::get(path, 200, page.to_string());
        routes.push(match &cursor {
            Some(c) => route.with_cursor(c),
            None => route,
        });
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
}

/// The invented account label of the config dir's `.claude.json`.
const ACCOUNT: &str = "cloud-cli-test@example.invalid";

/// The invented label a launcher recorded for the `status` session before any
/// read, which differs from [`ACCOUNT`].
const LAUNCHER_ACCOUNT: &str = "launcher-label";

/// The arguments as `&str`s.
fn refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

fn session_id_of(get: &Value) -> String {
    get["response_shape"]["id"].as_str().expect("id").to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_cli_json_outputs() {
    let mut log = TestLog::new("json-outputs");

    // The scripted API.
    let list: Vec<Value> =
        (1..=3).map(|n| fixture_json(&format!("real_list_page{n}.json"))).collect();
    let get1 = fixture_json("real_session_get1.json"); // finished, for status
    let get2 = fixture_json("real_session_get2.json"); // finished, for log
    let get3 = fixture_json("real_session_get3.json"); // idle, for send
    let (status_id, log_id, send_id) = (
        session_id_of(&get1),
        session_id_of(&get2),
        session_id_of(&get3),
    );
    let archived_id = "session_arch01";
    let missing_id = "session_missing01";
    let mut routes = Vec::new();
    chain("/v1/code/sessions", &list, &mut routes);
    for (id, get) in [(&status_id, &get1), (&log_id, &get2), (&send_id, &get3)] {
        routes.push(Route::get(
            &format!("/v1/code/sessions/{id}"),
            200,
            get.to_string(),
        ));
    }
    routes.push(Route::get(
        &format!("/v1/code/sessions/{status_id}/events"),
        200,
        fixture("real_events_s1_desc_page1.json"),
    ));
    let asc: Vec<Value> = (1..=4)
        .map(|n| fixture_json(&format!("real_events_s1_asc_page{n}.json")))
        .collect();
    chain(
        &format!("/v1/code/sessions/{log_id}/events"),
        &asc,
        &mut routes,
    );
    routes.push(Route::post(
        &format!("/v1/code/sessions/{send_id}/events"),
        201,
        fixture("post_answer_201.json"),
    ));
    routes.push(Route::get(
        &format!("/v1/code/sessions/{archived_id}"),
        200,
        fixture("session_archived.json"),
    ));
    let hand: Vec<Value> = (1..=3).map(|n| fixture_json(&format!("events_page{n}.json"))).collect();
    chain(
        &format!("/v1/code/sessions/{archived_id}/events"),
        &hand,
        &mut routes,
    );
    routes.push(Route::get(
        &format!("/v1/code/sessions/{missing_id}"),
        404,
        r#"{"type":"error","error":{"type":"not_found_error","message":"session not found"}}"#,
    ));
    let server = FixtureServer::start(routes).await;
    let env = Env {
        home: tempfile::tempdir().expect("temp home"),
        base: server.base.as_str().trim_end_matches('/').to_owned(),
    };
    let (claude_dir, _) = config_dir_with_credentials(FAR_FUTURE_MS);
    std::fs::write(
        claude_dir.path().join(".claude.json"),
        serde_json::json!({"oauthAccount": {"emailAddress": ACCOUNT}}).to_string(),
    )
    .expect("write .claude.json");
    let dir = claude_dir.path().to_str().expect("utf-8 path").to_owned();
    let cd = ["--claude-config-dir", dir.as_str()];
    // `args` followed by `--claude-config-dir <the test's dir>`.
    let with = |args: &[&str]| -> Vec<String> {
        args.iter().chain(cd.iter()).map(|a| (*a).to_owned()).collect()
    };

    // A launcher recorded the status session under its own label before any
    // read. A read without --account keeps that label (spec § Commands:
    // the default is the account already recorded for the session), so it
    // never conflicts with the launcher's record.
    std::fs::create_dir_all(env.ah_home()).expect("AH_HOME");
    {
        let registry = Registry::open(&env.ah_home().join("state.db"), None)
            .await
            .expect("open the local registry");
        let launched = CloudSessionRecord {
            session_id: status_id.clone(),
            account: LAUNCHER_ACCOUNT.to_owned(),
            state: CloudSessionState::Running,
            observed_at_ms: 1,
            ..CloudSessionRecord::default()
        };
        registry.record(&launched).await.expect("the launcher's record");
    }

    // list: one row per session, over the three real pages; all are
    // finished (each has a pushed branch). Every session is recorded.
    let args = with(&["list", "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let v = run.json();
    let rows = v["sessions"].as_array().expect("sessions");
    assert_eq!(rows.len(), 18);
    assert!(v["complete"].as_bool().unwrap());
    assert_eq!(v["registry"]["status"], "local_only");
    for row in rows {
        for key in [
            "id",
            "state",
            "title",
            "repository",
            "branches",
            "last_event_at",
        ] {
            assert!(row.get(key).is_some(), "row without {key}: {row}");
        }
        assert_eq!(row["state"], "finished", "{row}");
        assert!(row["branches"].as_array().is_some_and(|b| !b.is_empty()));
    }
    let want: Vec<&str> = list
        .iter()
        .flat_map(|p| p["data"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()))
        .collect();
    let got: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(got, want);
    // A state filter that matches none of them.
    let args = with(&["list", "--json", "--state", "idle"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0);
    assert_eq!(run.json()["sessions"].as_array().unwrap().len(), 0);

    // status: the single read plus the newest events page.
    let args = with(&["status", status_id.as_str(), "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["id"], status_id.as_str());
    assert_eq!(v["state"], "finished");
    assert_eq!(v["branches"], serde_json::json!(["claude/scrubbed-3"]));
    assert_eq!(v["url"], get1["response_shape"]["session_url"]);
    assert_eq!(v["last_event_seq"], 665);
    assert_eq!(v["worker_status"], "idle");
    assert!(v.get("status_line").is_some() && v.get("pending_action").is_some());
    assert!(v["rate_limit"]["status"].is_string(), "{v}");
    assert!(
        v["rate_limit"]["windows"].as_object().is_some_and(|w| !w.is_empty()),
        "{v}"
    );
    let status_reads: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.path == format!("/v1/code/sessions/{status_id}/events"))
        .collect();
    assert_eq!(status_reads.len(), 1);
    assert_eq!(status_reads[0].query_values("sort_order"), ["desc"]);

    // log: four ascending pages, 60 events; text, --since and NDJSON.
    let args = with(&["log", log_id.as_str()]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(
        run.stdout.lines().next().is_some_and(|l| l.starts_with("[1] ")),
        "{}",
        run.stdout
    );
    // Event 59 is a tool result, 58 a rate-limit event; 60 holds only a
    // thinking block, which the log leaves out.
    assert!(
        run.stdout.contains("[59] tool result: scrubbed-757"),
        "{}",
        run.stdout
    );
    assert!(
        run.stdout.contains("[58] rate limit allowed_warning"),
        "{}",
        run.stdout
    );
    assert!(!run.stdout.contains("[60] "), "{}", run.stdout);
    assert!(
        run.stdout.lines().all(|l| l.starts_with('[')),
        "one line per item"
    );
    let args = with(&["log", log_id.as_str(), "--since", "50", "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let seqs: Vec<u64> = run
        .stdout
        .lines()
        .map(|l| {
            let e: Value = serde_json::from_str(l).expect("one JSON event per line");
            e["sequence_num"].as_u64().expect("sequence_num")
        })
        .collect();
    assert_eq!(seqs, (51..=60).collect::<Vec<u64>>());
    let args = with(&["log", log_id.as_str(), "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.stdout.lines().count(), 60);
    let cursors: Vec<Vec<String>> = server
        .requests()
        .iter()
        .filter(|r| r.path == format!("/v1/code/sessions/{log_id}/events"))
        .map(|r| r.query_values("cursor").into_iter().map(str::to_owned).collect())
        .collect();
    assert_eq!(
        &cursors[..4],
        [
            vec![],
            vec!["15".to_owned()],
            vec!["30".to_owned()],
            vec!["45".to_owned()]
        ]
    );
    // --follow stops at an archived session after one poll.
    let args = with(&["log", archived_id, "--follow", "--interval", "1"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert!(run.stdout.contains("[8] "), "{}", run.stdout);

    // send: one user message; the sequence number and duplicate flag. The
    // session is idle, so `send` would follow its provisioning; this test is
    // not about that (`launch_past_the_container_limit_is_capacity_refused`
    // is), so it does not follow.
    let args = with(&[
        "send",
        send_id.as_str(),
        "-",
        "--json",
        "--provision-wait",
        "0",
    ]);
    let run = env.run(&refs(&args), Some("please continue"), &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["sequence_num"], 9);
    assert_eq!(v["duplicate"], false);
    let posts: Vec<_> =
        server.requests().into_iter().filter(|r| r.method == Method::POST).collect();
    assert_eq!(posts.len(), 1);
    let body: Value = serde_json::from_str(&posts[0].body).expect("post body");
    assert_eq!(
        body["events"][0]["payload"]["message"]["content"],
        "please continue"
    );
    assert_eq!(body["events"][0]["payload"]["session_id"], send_id.as_str());

    // send to an archived session: exit 7, nothing posted.
    let args = with(&["send", archived_id, "hello", "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 7);
    assert_eq!(run.error_code(), "session_archived");
    assert_eq!(
        server.requests().iter().filter(|r| r.method == Method::POST).count(),
        1,
        "nothing posted to the archived session"
    );

    // Exit 2: a malformed id, refused before any request.
    let before = server.requests().len();
    let args = with(&["status", "not-a-session", "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 2);
    assert_eq!(run.error_code(), "invalid_session_id");
    assert_eq!(server.requests().len(), before);

    // Exit 4: an unknown session.
    let args = with(&["status", missing_id, "--json"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 4);
    assert_eq!(run.error_code(), "not_found");
    // In text mode the error goes to stderr and stdout stays empty.
    let args = with(&["status", missing_id]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 4);
    assert!(
        run.stdout.is_empty() && run.stderr.contains(missing_id),
        "{}",
        run.stderr
    );

    // The same label given explicitly is no conflict.
    let args = with(&[
        "status",
        status_id.as_str(),
        "--json",
        "--account",
        LAUNCHER_ACCOUNT,
    ]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 0, "{}", run.stderr);

    // An explicit --account that differs from the recorded one is a
    // launch-fact conflict: the registry refuses it (exit 5) and nothing is
    // printed as a result.
    let args = with(&["status", status_id.as_str(), "--json", "--account", "other"]);
    let run = env.run(&refs(&args), None, &mut log).await;
    assert_eq!(run.status, 5);
    assert_eq!(run.error_code(), "registry");

    // Exit 3: no login, then an expired one; no request is made.
    let before = server.requests().len();
    let empty = tempfile::tempdir().expect("empty config dir");
    let empty_dir = empty.path().to_str().unwrap();
    let run = env
        .run(
            &[
                "status",
                status_id.as_str(),
                "--json",
                "--claude-config-dir",
                empty_dir,
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 3);
    assert_eq!(run.error_code(), "login_missing");
    let (expired, _) = config_dir_with_credentials(1_000);
    let expired_dir = expired.path().to_str().unwrap();
    let run = env
        .run(
            &["list", "--json", "--claude-config-dir", expired_dir],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 3);
    assert_eq!(run.error_code(), "login_expired");
    assert_eq!(server.requests().len(), before);

    // list --registry: no hub configured, so the local view, with its age.
    // It needs no login.
    let before = server.requests().len();
    let run = env
        .run(
            &[
                "list",
                "--registry",
                "--all",
                "--json",
                "--claude-config-dir",
                empty_dir,
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["view"], "local");
    assert!(
        v["local_age_ms"].as_i64().is_some_and(|age| age >= 0),
        "{v}"
    );
    assert!(v.get("hub_unavailable").is_none());
    let records = v["records"].as_array().expect("records");
    // The 18 listed (the status and log sessions among them), the one sent
    // to, and the archived one.
    assert_eq!(records.len(), 20, "{v}");
    assert_eq!(
        server.requests().len(),
        before,
        "list --registry reads no API"
    );
    let run = env.run(&["list", "--registry", "--json"], None, &mut log).await;
    assert_eq!(
        run.json()["records"].as_array().unwrap().len(),
        19,
        "archived left out"
    );

    // The records: local first, with the account, the state and the highest
    // sequence read; the token is nowhere in the database.
    let db_path = env.ah_home().join("state.db");
    let registry = Registry::open(&db_path, None).await.expect("open the local registry");
    let status_record = registry.get_local(&status_id).await.unwrap().expect("status record");
    assert_eq!(status_record.state, CloudSessionState::Finished);
    assert_eq!(status_record.last_event_seq, Some(665));
    assert_eq!(
        status_record.account, LAUNCHER_ACCOUNT,
        "list and status without --account kept the launcher's label"
    );
    assert_eq!(status_record.branches, ["claude/scrubbed-3"]);
    let log_record = registry.get_local(&log_id).await.unwrap().expect("log record");
    assert_eq!(log_record.account, ACCOUNT, "the .claude.json label");
    assert_eq!(log_record.last_event_seq, Some(60));
    let archived = registry.get_local(archived_id).await.unwrap().expect("archived record");
    assert_eq!(archived.state, CloudSessionState::Archived);
    assert_eq!(archived.last_event_seq, Some(8));
    assert_eq!(archived.account, ACCOUNT);
    assert_no_token_in(&env.ah_home());
}

/// No file under `dir` (the local database and its journal) holds the token.
fn assert_no_token_in(dir: &Path) {
    for entry in std::fs::read_dir(dir).expect("read AH_HOME") {
        let path = entry.expect("entry").path();
        if path.is_file() {
            let bytes = std::fs::read(&path).expect("read file");
            assert!(
                !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
                "the token is in {}",
                path.display()
            );
        }
    }
}

/// `send` to a session waiting on an approval is refused (exit 15,
/// `approval_pending`) and posts nothing, because a message supersedes the
/// pending request and the session may ask again (spec § Commands, `send`;
/// live on 2026-12-10: a send to a session waiting on `add_repo` took it to
/// `running`). `--supersede-approval` sends anyway.
///
/// Falsifying mutation: drop the `approval_pending` check in
/// `commands::send` — the first send posts and exits 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_refuses_while_an_approval_is_pending() {
    let mut log = TestLog::new("send-approval-pending");
    // `real_session_get3.json` waiting on an `add_repo` approval.
    let mut get = fixture_json("real_session_get3.json");
    let id = session_id_of(&get);
    {
        let session = get.get_mut("response_shape").expect("a wrapped session");
        session["worker_status"] = Value::from("requires_action");
        session["external_metadata"]["pending_action"] = serde_json::json!({
            "tool_name": "mcp__claude-code-remote__add_repo", "request_id": "req_add"
        });
    }
    let routes = vec![
        Route::get(&format!("/v1/code/sessions/{id}"), 200, get.to_string()),
        Route::post(
            &format!("/v1/code/sessions/{id}/events"),
            201,
            fixture("post_answer_201.json"),
        ),
    ];
    let server = FixtureServer::start(routes).await;
    let env = Env {
        home: tempfile::tempdir().expect("temp home"),
        base: server.base.as_str().trim_end_matches('/').to_owned(),
    };
    std::fs::create_dir_all(env.ah_home()).expect("AH_HOME");
    let (claude_dir, _) = config_dir_with_credentials(FAR_FUTURE_MS);
    let dir = claude_dir.path().to_str().expect("utf-8 path").to_owned();

    let run = env
        .run(
            &[
                "send",
                id.as_str(),
                "carry on",
                "--json",
                "--claude-config-dir",
                dir.as_str(),
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 15, "{}", run.stdout);
    assert_eq!(run.error_code(), "approval_pending");
    assert!(run.stdout.contains("add_repo"), "{}", run.stdout);
    assert_eq!(
        server.requests().iter().filter(|r| r.method == Method::POST).count(),
        0,
        "nothing posted while the approval is pending"
    );

    let run = env
        .run(
            &[
                "send",
                id.as_str(),
                "carry on",
                "--supersede-approval",
                "--provision-wait",
                "0",
                "--json",
                "--claude-config-dir",
                dir.as_str(),
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(
        server.requests().iter().filter(|r| r.method == Method::POST).count(),
        1
    );
}
