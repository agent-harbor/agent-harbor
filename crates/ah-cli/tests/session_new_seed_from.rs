// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FM2 V5 `e2e_seed_from_same_and_cross_agent`: `ah session new --seed-from`
//! (`specs/Persistent-Agents.md` § Seeding a session; `specs/CLI/session.md`,
//! `--seed-from`; `specs/Agent-Session-Supervision.md` §7.3).
//!
//! A recorded Claude Code parent — a synthetic transcript with two completed
//! turns and a later turn in flight, converted by the real `ah session
//! import` — is registered on a real in-process `ah-rest-server` (single-user
//! mode, an API key, a real SQLite database and recordings directory) and its
//! frames uploaded. The real `ah session new --seed-from <parent> --agent
//! <claude|codex> --cwd <other dir> --role reviewer --non-interactive
//! "SEED-TASK"` then runs the real `claude` and the real `codex` under the
//! real recorder against the repository's scenario mock LLM.
//!
//! For each target the seeded session's first request holds the parent's
//! history up to its latest completed turn, then SEED-TASK, with the seeded
//! cwd and role; the in-flight turn is not in it; it does not reproduce the
//! parent's request prefix (a cache write). The seeded row names the parent
//! as `forkedFrom` with its `seededFrom` import record (Codex: `lossless`
//! false and the loss notice on stderr). The parent is unchanged: its native
//! transcript and the server's AHR have the same sha256 before and after, and
//! its next request (the parent resumed by `ah session resume`) carries
//! neither SEED-TASK nor the seeded answer. `--agent gemini` from the Claude
//! Code parent is refused by the import preflight and leaves no row, seed
//! file or agent session behind.
//!
//! # Mocks
//!
//! * The model provider is the scenario mock LLM, a loopback
//!   `llm-api-proxy test-server` answering every request with one fixed line
//!   and logging the request bodies. It stands in for the Anthropic and
//!   OpenAI APIs, which a test must not call (cost, credentials,
//!   nondeterminism); what is judged is the request each real agent builds
//!   from its seeded session, which the mock records unchanged.
//! * Every proxy variable points at a blocking proxy that refuses
//!   everything, so a request for any host but the loopback mock fails
//!   visibly instead of leaving the machine.
//!
//! The CLI, the REST server, the recorder, the agents and the filesystem are
//! real. The real-binary tests skip visibly (printed and recorded with
//! `ci-skip-tracker`) when `claude` or `codex` is not on `PATH`;
//! `AH_TEST_REQUIRE_REAL_CLAUDE=1` / `AH_TEST_REQUIRE_REAL_CODEX=1` turn the
//! skip into a failure. Unix-only, like the FSA7 suites it follows.

#![cfg(unix)]

#[path = "common/archived_session_fixture.rs"]
mod archived_session_fixture;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ah_process_output::ReliableOutput;
use archived_session_fixture::{
    BlockingProxy, MOCK_REPLY, REQUIRE_REAL_CLAUDE_ENV, REQUIRE_REAL_CODEX_ENV, ScenarioMockLlm,
    real_binary_or_skip, strings_in,
};
use failure_log::FailureLog;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SUITE: &str = "session-new-seed-from";
const API_KEY: &str = "fm2-seed-test-api-key";
const AH_RUN_TIMEOUT: Duration = Duration::from_secs(300);

const PARENT_NATIVE: &str = "22222222-3333-4444-8555-666666666666";
const FIRST_MARKER: &str = "SEED-FIRST-USER-4b1e";
const TOOL_MARKER: &str = "SEED-TOOL-OUTPUT-9a2c";
const ANSWER_MARKER: &str = "SEED-FIRST-ANSWER-0d7f";
const SECOND_MARKER: &str = "SEED-SECOND-USER-c3a8";
const SECOND_ANSWER_MARKER: &str = "SEED-SECOND-ANSWER-61e5";
const IN_FLIGHT_MARKER: &str = "SEED-IN-FLIGHT-USER-f20b";
const IN_FLIGHT_CALL_MARKER: &str = "SEED-IN-FLIGHT-CALL-8e44";
const SEED_TASK: &str = "SEED-TASK";
/// Text of the `reviewer` role's prompt (`ah-lib/roles/reviewer/`).
const ROLE_MARKER: &str = "Adversarial Code Reviewer";

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("ah").to_path_buf()
}

/// Temporary `HOME`, `AH_HOME`, `TMPDIR`, agent stores, the parent's working
/// directory, the seeded session's (another directory, a git repository) and
/// an unrelated directory the commands run from.
struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
    claude_config: PathBuf,
    codex_home: PathBuf,
    unrelated_cwd: PathBuf,
    parent_work: PathBuf,
    seed_work: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical temp dir");
        let env = Self {
            home: root.join("home"),
            ah_home: root.join("ah-home"),
            tmpdir: root.join("tmp"),
            claude_config: root.join("claude-config"),
            codex_home: root.join("codex-home"),
            unrelated_cwd: root.join("unrelated"),
            parent_work: root.join("parent-work"),
            seed_work: root.join("seed-work"),
            root,
            _tmp: tmp,
        };
        for dir in [
            &env.home,
            &env.ah_home,
            &env.tmpdir,
            &env.claude_config,
            &env.codex_home,
            &env.unrelated_cwd,
            &env.parent_work,
            &env.seed_work,
        ] {
            std::fs::create_dir_all(dir).expect("create env dir");
        }
        for dir in [&env.parent_work, &env.seed_work] {
            let git = Command::new("git")
                .args(["init", "-q", "--initial-branch=main"])
                .current_dir(dir)
                .reliable_output()
                .expect("git init");
            assert!(git.status.success(), "git init: {git:?}");
        }
        env
    }

    fn daemon_db(&self) -> PathBuf {
        self.ah_home.join("daemon.sqlite")
    }

    /// `ah <args>` in the environment, with `path` as `PATH` and `extra`
    /// variables. The test-suite identity (`AH_TEST_SUITE_*`) is kept, so a
    /// daemon a launch starts is bound to the test run.
    fn ah(
        &self,
        log: &mut FailureLog,
        label: &str,
        args: &[&str],
        path: &str,
        extra: &[(&str, String)],
    ) -> Output {
        let mut command = Command::new(ah_bin());
        command
            .args(args)
            .current_dir(&self.unrelated_cwd)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.daemon_db())
            .env("TMPDIR", &self.tmpdir)
            .env("CLAUDE_CONFIG_DIR", &self.claude_config)
            .env("CODEX_HOME", &self.codex_home)
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        // `AH_LAUNCH_DB_WAIT_SECS` is the suite's backstop for the launch's
        // five-second database bound (`scripts/run-test-suite.sh`,
        // `run_sessions::launch_database_lock_wait`). The seeded launch is the
        // first to create and migrate this test's own `daemon.sqlite`, which
        // on a loaded host takes about five seconds on its own; without the
        // backstop that `env_clear` would drop, the launch goes on without its
        // row and the test fails on host load, not on the seed.
        for (name, value) in std::env::vars() {
            if name.starts_with("AH_TEST_SUITE_") || name == "AH_LAUNCH_DB_WAIT_SECS" {
                command.env(name, value);
            }
        }
        for (name, value) in extra {
            command.env(name, value);
        }
        let output = output_within(command, AH_RUN_TIMEOUT, &format!("ah {}", args.join(" ")));
        log.note(&format!("ah {}", args.join(" ")));
        log.output(label, &output);
        output
    }

    /// Every file under the temporary trees, relative to the root.
    fn files(&self) -> BTreeSet<PathBuf> {
        let mut files = BTreeSet::new();
        collect_files(&self.root, &mut files);
        files
            .into_iter()
            .filter(|path| !path.components().any(|c| c.as_os_str() == ".git"))
            .map(|path| path.strip_prefix(&self.root).expect("under root").to_path_buf())
            .collect()
    }
}

fn collect_files(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.map_while(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            out.insert(path.join(""));
            collect_files(&path, out);
        } else {
            out.insert(path);
        }
    }
}

/// `command.output()` (stdin null), killed and failing the test after
/// `timeout`.
fn output_within(mut command: Command, timeout: Duration, what: &str) -> Output {
    use std::io::Read;
    use wait_timeout::ChildExt;
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("spawn {what}: {err}"));
    let mut stdout = child.stdout.take().expect("stdout");
    let mut stderr = child.stderr.take().expect("stderr");
    let out_thread = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });
    let err_thread = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        buffer
    });
    let status = match child.wait_timeout(timeout).expect("wait") {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what} did not finish within {}s", timeout.as_secs());
        }
    };
    Output {
        status,
        stdout: out_thread.join().unwrap_or_default(),
        stderr: err_thread.join().unwrap_or_default(),
    }
}

fn combined(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `PATH` with `binary`'s directory first, then the system directories.
fn path_with(binary: Option<&Path>) -> String {
    let mut parts = Vec::new();
    if let Some(binary) = binary {
        parts.push(binary.parent().expect("binary dir").display().to_string());
    }
    if let Ok(git) = which::which("git") {
        parts.push(git.parent().expect("git dir").display().to_string());
    }
    parts.extend(["/usr/bin".to_string(), "/bin".to_string()]);
    parts.join(":")
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------------------------------------------------------------------------
// The parent and the test server
// ---------------------------------------------------------------------------

/// A Claude Code transcript recorded in `cwd`: two completed turns (the
/// first with a tool call and its result), then a turn in flight — a user
/// input and a tool call no result completes. Synthetic.
fn write_parent_transcript(dir: &Path, cwd: &Path) -> PathBuf {
    let record = |fields: Value| {
        let mut record = json!({
            "parentUuid": null, "isSidechain": false, "userType": "external",
            "cwd": cwd, "sessionId": PARENT_NATIVE, "version": "2.1.300",
            "gitBranch": "main",
        });
        for (key, value) in fields.as_object().expect("object") {
            record[key] = value.clone();
        }
        record.to_string()
    };
    let assistant = |uuid: &str, parent: &str, ts: &str, content: Value| {
        record(json!({
            "type": "assistant", "uuid": uuid, "parentUuid": parent, "timestamp": ts,
            "message": {"role": "assistant", "model": "claude-synthetic-1", "content": content},
        }))
    };
    let user = |uuid: &str, parent: Option<&str>, ts: &str, content: Value| {
        record(json!({
            "type": "user", "uuid": uuid, "parentUuid": parent, "timestamp": ts,
            "message": {"role": "user", "content": content},
        }))
    };
    let lines = [
        user(
            "u1",
            None,
            "2026-01-02T03:04:05.000Z",
            json!(format!("{FIRST_MARKER} list the files")),
        ),
        assistant(
            "a1",
            "u1",
            "2026-01-02T03:04:06.000Z",
            json!([
                // Thinking: Codex's writer loses it, so the Codex seed is
                // lossy and reports it (the loss notice).
                {"type": "thinking", "thinking": "SEED-THINKING-71c0", "signature": "sig"},
                {"type": "text", "text": "Listing them."},
                {"type": "tool_use", "id": "toolu_seed_1", "name": "Bash", "input": {"command": "ls"}},
            ]),
        ),
        user(
            "u2",
            Some("a1"),
            "2026-01-02T03:04:07.000Z",
            json!([{"type": "tool_result", "tool_use_id": "toolu_seed_1",
                    "content": [{"type": "text", "text": TOOL_MARKER}], "is_error": false}]),
        ),
        assistant(
            "a2",
            "u2",
            "2026-01-02T03:04:08.000Z",
            json!([{"type": "text", "text": format!("{ANSWER_MARKER} done.")}]),
        ),
        user(
            "u3",
            Some("a2"),
            "2026-01-02T03:05:00.000Z",
            json!(format!("{SECOND_MARKER} and the tests?")),
        ),
        assistant(
            "a3",
            "u3",
            "2026-01-02T03:05:01.000Z",
            json!([{"type": "text", "text": format!("{SECOND_ANSWER_MARKER} they pass.")}]),
        ),
        user(
            "u4",
            Some("a3"),
            "2026-01-02T03:06:00.000Z",
            json!(format!("{IN_FLIGHT_MARKER} now refactor it")),
        ),
        assistant(
            "a4",
            "u4",
            "2026-01-02T03:06:01.000Z",
            json!([{"type": "tool_use", "id": "toolu_seed_2", "name": "Bash",
                    "input": {"command": format!("echo {IN_FLIGHT_CALL_MARKER}")}}]),
        ),
    ];
    let path = dir.join(format!("{PARENT_NATIVE}.jsonl"));
    std::fs::create_dir_all(dir).expect("fixture dir");
    std::fs::write(&path, lines.join("\n") + "\n").expect("write fixture");
    path
}

/// Convert the parent with the real `ah session import`.
fn import_parent(env: &Env, log: &mut FailureLog) -> (PathBuf, PathBuf, Value) {
    let fixtures = env.root.join("fixtures");
    let native = write_parent_transcript(&fixtures.join("native"), &env.parent_work);
    let ahr = fixtures.join("imported.ahr");
    let output = env.ah(
        log,
        "import",
        &[
            "--json",
            "session",
            "import",
            native.to_str().expect("utf-8"),
            "--agent",
            "claude-code",
            "--output",
            ahr.to_str().expect("utf-8"),
        ],
        &path_with(None),
        &[],
    );
    assert!(output.status.success(), "import: {}", combined(&output));
    let result = serde_json::from_slice(&output.stdout).expect("import JSON");
    (native, ahr, result)
}

/// `ahr` (the imported parent) with the account handoff of a session that
/// has no account (no associated account, unrestricted, no exposure)
/// inserted after its first agent event (the session information), where
/// the server writes one at a session's start. The later agent events move
/// up by one `event_idx`.
///
/// Why: a seed refuses a recording that carries no account handoff (FM2
/// Spec Changes record 22), and `ah session import` writes none, so without
/// this the imported parent could not be seeded from at all. Whether an
/// imported session's recording should carry a handoff is an open question
/// for the operator; until it is settled this suite, which judges what a
/// seed carries, gives its parent the empty one. The refusal of an imported
/// recording that carries none is pinned in `crate::session_seed`'s unit
/// tests (`test_a_seed_from_an_imported_recording_without_a_handoff_is_refused`).
fn with_account_handoff(ahr: &Path) -> PathBuf {
    use ah_recorder::format::{RecAgentEvent, session_event_kind_tag};
    use ah_recorder::{AhrReader, AhrWriter, Record, WriterConfig};

    let records = AhrReader::new(ahr)
        .expect("open the imported AHR")
        .read_all_records()
        .expect("read the imported AHR");
    let output = ahr.with_file_name("imported-with-handoff.ahr");
    let mut writer = AhrWriter::create(&output, WriterConfig::default()).expect("create AHR");
    let handoff = ah_rest_api_contract::SessionEvent::session_account_handoff(
        &ah_rest_api_contract::SwitchOsAccountHandoff::default(),
        1,
    );
    let mut shift = None;
    for record in records {
        let record = match (record, shift) {
            (Record::AgentEvent(mut event), Some(by)) => {
                event.event_idx += by;
                Record::AgentEvent(event)
            }
            (record, _) => record,
        };
        let first_event = match (&record, shift) {
            (Record::AgentEvent(event), None) => Some((event.header.ts_ns, event.event_idx)),
            _ => None,
        };
        writer.append_record_sync(record).expect("append record");
        if let Some((ts_ns, event_idx)) = first_event {
            writer
                .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                    ts_ns,
                    event_idx + 1,
                    session_event_kind_tag(&handoff),
                    serde_json::to_vec(&handoff).expect("handoff JSON"),
                )))
                .expect("append the handoff");
            shift = Some(1);
        }
    }
    assert!(shift.is_some(), "the imported AHR has an agent event");
    writer.finalize().expect("finalize AHR");
    output
}

struct TestServer {
    url: String,
    handle: tokio::task::JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A real single-user `ah-rest-server` with a recordings directory and an API
/// key.
async fn start_server() -> TestServer {
    let tmp = tempfile::tempdir().expect("server dir");
    let recordings = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("recordings dir");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ah_rest_server::ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings),
        api_key: Some(API_KEY.to_string()),
        ..Default::default()
    };
    let deps =
        ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = server.serve().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while client
        .get(format!("{url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    TestServer {
        url,
        handle,
        _tmp: tmp,
    }
}

/// The server's AHR of `session_id`.
async fn server_recording(server: &TestServer, session_id: &str) -> Vec<u8> {
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions/{session_id}/recording?format=ahr",
            server.url
        ))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("download recording");
    assert!(response.status().is_success(), "recording of {session_id}");
    response.bytes().await.expect("bytes").to_vec()
}

/// Run `ah` off the runtime thread, so the in-process server keeps serving.
async fn ah_async(
    env: &Arc<Env>,
    log: FailureLog,
    label: &'static str,
    args: Vec<String>,
    path: String,
    extra: Vec<(&'static str, String)>,
) -> (Output, FailureLog) {
    let env = env.clone();
    tokio::task::spawn_blocking(move || {
        let mut log = log;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = env.ah(&mut log, label, &args, &path, &extra);
        (output, log)
    })
    .await
    .expect("ah task")
}

/// Every session row of the daemon database: `(id, forked_from_session_id,
/// runtime_config)`.
fn session_rows(env: &Env) -> Vec<(String, Option<String>, Option<String>)> {
    let path = env.daemon_db();
    if !path.exists() {
        return Vec::new();
    }
    let db =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open daemon database");
    let mut statement = db
        .prepare("SELECT id, forked_from_session_id, runtime_config FROM sessions")
        .expect("query sessions");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("rows")
        .map(|row| row.expect("row"))
        .collect()
}

/// The `ah session new --seed-from` arguments for `agent`, with the launcher
/// composition of the direct-launcher end-to-end suites (no sandbox, an
/// in-place working copy, no snapshots, the caller's home, no daemon).
fn seed_args(env: &Env, parent: &str, agent: &str, llm_api: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "--json",
        "session",
        "new",
        "--seed-from",
        parent,
        "--agent",
        agent,
        "--cwd",
        env.seed_work.to_str().expect("utf-8"),
        "--role",
        "reviewer",
        "--non-interactive",
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--fs-snapshots",
        "disable",
        "--home-isolation",
        "host",
        "--no-monitoring",
        "--no-detach",
    ]
    .map(str::to_string)
    .to_vec();
    if let Some(url) = llm_api {
        args.extend(["--llm-api".to_string(), url.to_string()]);
    }
    args.push(SEED_TASK.to_string());
    args
}

fn server_env(server: &TestServer) -> Vec<(&'static str, String)> {
    vec![
        ("AH_REMOTE_SERVER", server.url.clone()),
        ("AH_API_KEY", API_KEY.to_string()),
    ]
}

/// The request whose last user message carries SEED-TASK: the seeded
/// session's first request.
fn first_seeded_request(bodies: &[Value]) -> Value {
    bodies
        .iter()
        .find(|body| strings_in(body).iter().any(|text| text.contains(SEED_TASK)))
        .cloned()
        .unwrap_or_else(|| panic!("a request carries {SEED_TASK}: {bodies:#?}"))
}

/// The positions in `parts` of the parts that carry `needle`.
fn position(parts: &[Value], needle: &str) -> Option<usize> {
    parts
        .iter()
        .position(|part| strings_in(part).iter().any(|text| text.contains(needle)))
}

/// The seeded request's conversation holds the parent's history up to its
/// latest completed turn, in order, before SEED-TASK, and nothing of the
/// turn in flight.
fn assert_holds_the_cut(parts: &[Value], request: &Value, agent: &str) {
    let task = position(parts, SEED_TASK).unwrap_or_else(|| panic!("{agent}: {SEED_TASK}"));
    let mut previous = None;
    for marker in [
        FIRST_MARKER,
        TOOL_MARKER,
        ANSWER_MARKER,
        SECOND_MARKER,
        SECOND_ANSWER_MARKER,
    ] {
        let at = position(parts, marker)
            .unwrap_or_else(|| panic!("{agent}: {marker} in the seeded request {request:#}"));
        assert!(at < task, "{agent}: {marker} is history before the task");
        assert!(
            previous.is_none_or(|previous| previous <= at),
            "{agent}: in order"
        );
        previous = Some(at);
    }
    for marker in [IN_FLIGHT_MARKER, IN_FLIGHT_CALL_MARKER] {
        assert!(
            !strings_in(request).iter().any(|text| text.contains(marker)),
            "{agent}: the turn in flight ({marker}) is not seeded: {request:#}"
        );
    }
}

/// The seeded session's row: it names the parent as `forkedFrom` and holds
/// its import record.
fn seeded_row(env: &Env, parent: &str, before: &BTreeSet<String>) -> Value {
    let rows: Vec<_> = session_rows(env)
        .into_iter()
        .filter(|(id, _, _)| !before.contains(id))
        .collect();
    let seeded: Vec<_> = rows
        .iter()
        .filter(|(_, forked_from, _)| forked_from.as_deref() == Some(parent))
        .collect();
    assert_eq!(
        seeded.len(),
        1,
        "one new row names the parent as forkedFrom: {rows:#?}"
    );
    let runtime: Value =
        serde_json::from_str(seeded[0].2.as_deref().expect("runtime_config")).expect("JSON");
    runtime["seededFrom"].clone()
}

struct Parent {
    server: TestServer,
    id: String,
    native: PathBuf,
    native_sha: String,
    ahr_sha: String,
}

async fn parent(env: &Env, log: &mut FailureLog) -> Parent {
    let (native, imported, import) = import_parent(env, log);
    let ahr = with_account_handoff(&imported);
    let server = start_server().await;
    let id = archived_session_fixture::upload_imported(
        &server.url,
        &format!("ApiKey {API_KEY}"),
        &native,
        &ahr,
        &import,
    )
    .await;
    let native_sha = sha256(&std::fs::read(&native).expect("native"));
    let ahr_sha = sha256(&server_recording(&server, &id).await);
    Parent {
        server,
        id,
        native,
        native_sha,
        ahr_sha,
    }
}

impl Parent {
    async fn assert_unchanged(&self) {
        assert_eq!(
            sha256(&std::fs::read(&self.native).expect("native")),
            self.native_sha,
            "the parent's native transcript is unchanged"
        );
        assert_eq!(
            sha256(&server_recording(&self.server, &self.id).await),
            self.ahr_sha,
            "the server's AHR of the parent is unchanged"
        );
    }
}

fn claude_env(mock: &ScenarioMockLlm, proxy: &BlockingProxy) -> Vec<(&'static str, String)> {
    let mut extra = proxy.env();
    extra.extend([
        ("ANTHROPIC_BASE_URL", mock.url.clone()),
        (
            "ANTHROPIC_API_KEY",
            "sk-ant-test-dummy-not-a-real-key".to_string(),
        ),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
        ("DISABLE_AUTOUPDATER", "1".to_string()),
        ("DISABLE_TELEMETRY", "1".to_string()),
        ("DISABLE_ERROR_REPORTING", "1".to_string()),
    ]);
    extra
}

/// The seeded request names the seeded session's working directory and
/// never the parent's.
fn assert_runs_in_the_seeded_cwd(env: &Env, request: &Value, agent: &str) {
    let texts = strings_in(request);
    assert!(
        texts.iter().any(|text| text.contains(env.seed_work.to_str().unwrap())),
        "{agent}: the seeded session runs in its own cwd: {request:#}"
    );
    assert!(
        !texts.iter().any(|text| text.contains(env.parent_work.to_str().unwrap())),
        "{agent}: the parent's cwd is not the seeded session's: {request:#}"
    );
}

/// The seed directory a launch writes in the seeded cwd is gone after it.
fn assert_no_seed_left(env: &Env) {
    let left: Vec<_> = std::fs::read_dir(&env.seed_work)
        .expect("seed cwd")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".ah-seed-"))
        .map(|entry| entry.path())
        .collect();
    assert!(
        left.is_empty(),
        "the seed was removed after the carry: {left:?}"
    );
}

// ---------------------------------------------------------------------------
// End to end
// ---------------------------------------------------------------------------

/// FM2 V5: a Claude Code parent seeded into the real `claude` (same agent)
/// and the real `codex` (another agent); `--agent gemini` refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_seed_from_same_and_cross_agent() {
    let test = "e2e_seed_from_same_and_cross_agent";
    let Some(claude) = real_binary_or_skip("claude", REQUIRE_REAL_CLAUDE_ENV, test) else {
        return;
    };
    let Some(codex) = real_binary_or_skip("codex", REQUIRE_REAL_CODEX_ENV, test) else {
        return;
    };
    let env = Arc::new(Env::new());
    let mut log = FailureLog::new(SUITE, "e2e");
    let parent = parent(&env, &mut log).await;
    let proxy = BlockingProxy::start();

    // --- Cross-agent into Gemini CLI: refused by the preflight, nothing
    // written (no row, no seed, no agent session).
    let rows_before: BTreeSet<String> = session_rows(&env).into_iter().map(|row| row.0).collect();
    let files_before = env.files();
    let mut extra = server_env(&parent.server);
    extra.extend(proxy.env());
    let (output, next_log) = ah_async(
        &env,
        log,
        "seed-gemini",
        seed_args(&env, &parent.id, "gemini", None),
        path_with(which::which("gemini").ok().as_deref()),
        extra,
    )
    .await;
    log = next_log;
    assert!(
        !output.status.success(),
        "gemini is refused: {}",
        combined(&output)
    );
    let refusal = combined(&output);
    // The preflight names the target and its reason. The imported parent
    // carries raw native records, so the import is lossy, which the default
    // context policy refuses before it reaches the undeclared context limit.
    assert!(
        refusal.contains(&format!("cannot seed a gemini session from {}", parent.id))
            && (refusal.contains("is lossy")
                || refusal.contains("its context limit is not declared")),
        "the preflight names the reason: {refusal}"
    );
    let rows_after: BTreeSet<String> = session_rows(&env).into_iter().map(|row| row.0).collect();
    assert_eq!(
        rows_after, rows_before,
        "a refused seed registers no session row"
    );
    let new_files: Vec<_> = env.files().difference(&files_before).cloned().collect();
    assert!(
        new_files
            .iter()
            .all(|path| path.starts_with("tmp") || path.starts_with("ah-home")),
        "a refused seed writes no seed and no agent session: {new_files:?}"
    );
    assert!(
        !new_files
            .iter()
            .any(|path| path.to_string_lossy().contains(".ah-seed-")
                || path.starts_with("home/.gemini")),
        "{new_files:?}"
    );

    // --- Same agent: Claude Code.
    let claude_mock = ScenarioMockLlm::start(&env.root, "claude");
    let rows_before: BTreeSet<String> = session_rows(&env).into_iter().map(|row| row.0).collect();
    let mut extra = server_env(&parent.server);
    extra.extend(claude_env(&claude_mock, &proxy));
    let (output, next_log) = ah_async(
        &env,
        log,
        "seed-claude",
        seed_args(&env, &parent.id, "claude", Some(&claude_mock.url)),
        path_with(Some(&claude)),
        extra,
    )
    .await;
    log = next_log;
    assert!(
        output.status.success(),
        "claude seed: {}",
        combined(&output)
    );
    assert!(
        combined(&output).contains(MOCK_REPLY),
        "claude talked to the mock"
    );
    let seeded = first_seeded_request(&claude_mock.bodies());
    let messages = seeded["messages"].as_array().expect("Anthropic messages").clone();
    assert_holds_the_cut(&messages, &seeded, "claude");
    let system = serde_json::to_string(&seeded["system"]).unwrap_or_default();
    assert!(
        system.contains(ROLE_MARKER),
        "the role is the seeded session's system prompt"
    );
    assert_runs_in_the_seeded_cwd(&env, &seeded, "claude");
    let record = seeded_row(&env, &parent.id, &rows_before);
    assert_eq!(record["parentSessionId"], parent.id.as_str());
    assert_eq!(record["sourceAgent"], "claude-code");
    assert_eq!(record["targetAgent"], "claude-code");
    assert_eq!(record["mode"], "native");
    assert!(record["coveredEventSeq"].as_u64().is_some(), "{record}");
    let claude_covered = record["coveredEventSeq"].clone();
    assert!(record["artifactDigest"].as_str().is_some_and(|d| d.starts_with("sha256:")));
    assert_ne!(
        record["nativeSessionId"], PARENT_NATIVE,
        "a fresh native session"
    );
    assert!(record["capabilityRevision"].as_str().is_some_and(|r| !r.is_empty()));
    assert_no_seed_left(&env);
    parent.assert_unchanged().await;

    // --- Another agent: Codex.
    let codex_mock = ScenarioMockLlm::start(&env.root, "codex");
    std::fs::write(
        env.codex_home.join("config.toml"),
        format!(
            "model = \"test-model\"\nmodel_provider = \"agent_harbor\"\n\
             [model_providers.agent_harbor]\nname = \"agent_harbor\"\n\
             base_url = \"{}/v1\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n\
             [features]\nresponses_websockets = false\nresponses_websockets_v2 = false\n",
            codex_mock.url
        ),
    )
    .expect("write codex config");
    let rows_before: BTreeSet<String> = session_rows(&env).into_iter().map(|row| row.0).collect();
    let mut extra = server_env(&parent.server);
    extra.extend(proxy.env());
    extra.push(("OPENAI_API_KEY", "test-fm2-seed-key".to_string()));
    // The parent is named by an id prefix here: `--seed-from` takes a
    // SESSION_ID as every session argument does (`specs/CLI/session.md`), so
    // the launch resolves it on the server before it reads the recording,
    // and the record and the notice below name the full id.
    assert!(
        parent.id.len() > 12,
        "a prefix shorter than the id: {}",
        parent.id
    );
    let (output, next_log) = ah_async(
        &env,
        log,
        "seed-codex",
        seed_args(&env, &parent.id[..12], "codex", None),
        path_with(Some(&codex)),
        extra,
    )
    .await;
    log = next_log;
    assert!(output.status.success(), "codex seed: {}", combined(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "note: seeded from {} (claude-code → codex) is lossy: ",
            parent.id
        )),
        "the loss notice: {stderr}"
    );
    // FM2 Spec Changes record 18 (approved 2026-12-01): the import record and
    // coverage are folded into the launcher's one `--json` object, never
    // printed as a line of their own. A foreground launch prints no object of
    // its own (its stdout is the agent's), so no stdout line carries them.
    // The detached payload that does is covered by
    // `test_a_seeded_launch_folds_its_record_and_coverage_into_its_json_object`.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let seed_lines: Vec<&str> = stdout
        .lines()
        .filter(|line| {
            serde_json::from_str::<Value>(line).is_ok_and(|value| {
                value.get("seededFrom").is_some() || value.get("coverage").is_some()
            })
        })
        .collect();
    assert!(
        seed_lines.is_empty(),
        "no separate seed line on stdout: {seed_lines:?}\n{}",
        combined(&output)
    );
    let seeded = first_seeded_request(&codex_mock.bodies());
    let input = seeded["input"].as_array().expect("a Responses API input").clone();
    assert_holds_the_cut(&input, &seeded, "codex");
    // Codex has no system-prompt channel: the role and the task are composed
    // into the seeded session's first turn.
    let task_at = position(&input, SEED_TASK).expect("task");
    assert!(
        strings_in(&input[task_at]).iter().any(|text| text.contains(ROLE_MARKER)),
        "the role is composed into the first turn: {:#}",
        input[task_at]
    );
    assert_runs_in_the_seeded_cwd(&env, &seeded, "codex");
    let record = seeded_row(&env, &parent.id, &rows_before);
    assert_eq!(record["targetAgent"], "codex");
    assert_eq!(record["lossless"], false);
    assert_eq!(
        record["coveredEventSeq"], claude_covered,
        "both seeds of the unchanged parent cover its same latest completed turn"
    );
    assert_no_seed_left(&env);
    parent.assert_unchanged().await;

    // --- The parent's next request: the parent resumed through its own
    // archive, which carries neither the seeded task nor the seeded answer;
    // and the Claude seed did not reproduce the parent's request prefix.
    let probe = format!("SEED-PARENT-PROBE-{}", uuid::Uuid::new_v4().simple());
    let before_probe = claude_mock.bodies().len();
    let mut extra = claude_env(&claude_mock, &proxy);
    extra.push((
        "CLAUDE_CONFIG_DIR",
        env.root.join("parent-claude").display().to_string(),
    ));
    let (output, _log) = ah_async(
        &env,
        log,
        "parent-next-request",
        [
            "--json",
            "session",
            "resume",
            &parent.id,
            "--server",
            &parent.server.url,
            "--api-key",
            API_KEY,
            "--agent",
            "claude-code",
            "--non-interactive",
            "--message",
            &probe,
        ]
        .map(str::to_string)
        .to_vec(),
        path_with(Some(&claude)),
        extra,
    )
    .await;
    assert!(
        output.status.success(),
        "parent resume: {}",
        combined(&output)
    );
    let bodies = claude_mock.bodies();
    let parent_request = bodies[before_probe..]
        .iter()
        .find(|body| strings_in(body).iter().any(|text| text.contains(&probe)))
        .cloned()
        .unwrap_or_else(|| panic!("the parent's next request: {bodies:#?}"));
    for leaked in [SEED_TASK, MOCK_REPLY] {
        assert!(
            !strings_in(&parent_request["messages"]).iter().any(|text| text.contains(leaked)),
            "the parent's next request does not carry {leaked}: {parent_request:#}"
        );
    }
    let report = ah_agents::agent_fork::matrix::compare_fork_prefix(
        ah_agents::agent_fork::matrix::WireFormat::AnthropicMessages,
        &parent_request,
        MOCK_REPLY,
        SEED_TASK,
        &first_seeded_request(&bodies),
    );
    assert!(
        !report.parent_prefix_reproduced,
        "the seeded session's first request is a cache write, not a read of the parent's: \
         {report:?}"
    );
    parent.assert_unchanged().await;
    // The blocking proxy refused everything that tried to leave; Codex's
    // own background calls (its ChatGPT and GitHub endpoints) are among
    // them. No model request went anywhere but the mock.
    let model_hosts: Vec<String> = proxy
        .attempts()
        .into_iter()
        .filter(|line| line.contains("api.anthropic.com") || line.contains("api.openai.com"))
        .collect();
    assert!(
        model_hosts.is_empty(),
        "every model request reached the mock: {model_hosts:?}"
    );
}

/// `--seed-from` belongs to `ah session new` only, and needs a task; both
/// are refused before anything is contacted or written.
#[test]
fn test_seed_from_is_accepted_only_by_session_new_and_needs_a_task() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "flags");
    let path = path_with(None);
    for launcher in [vec!["claude"], vec!["codex"], vec!["agent", "start"]] {
        let mut args = launcher.clone();
        args.extend(["--seed-from", "some-session", "task"]);
        let output = env.ah(&mut log, "launcher", &args, &path, &[]);
        assert!(!output.status.success());
        assert!(
            combined(&output).contains("unexpected argument '--seed-from'"),
            "{launcher:?}: {}",
            combined(&output)
        );
    }
    let before = env.files();
    let unreachable = [
        ("AH_REMOTE_SERVER", "http://127.0.0.1:9".to_string()),
        ("AH_API_KEY", "x".to_string()),
    ];
    let output = env.ah(
        &mut log,
        "no-task",
        &[
            "session",
            "new",
            "--agent",
            "claude",
            "--seed-from",
            "some-session",
            "--non-interactive",
        ],
        &path,
        &unreachable,
    );
    assert!(!output.status.success());
    assert!(
        combined(&output).contains("--seed-from needs a task"),
        "{}",
        combined(&output)
    );
    let output = env.ah(
        &mut log,
        "server",
        &[
            "session",
            "new",
            "--agent",
            "claude",
            "--seed-from",
            "some-session",
            "--server",
            "http://127.0.0.1:9",
            "task",
        ],
        &path,
        &unreachable,
    );
    assert!(!output.status.success());
    assert!(
        combined(&output).contains("--server / --api-base-url"),
        "{}",
        combined(&output)
    );
    let written: Vec<_> = env
        .files()
        .difference(&before)
        .filter(|path| !path.starts_with("tmp") && !path.starts_with("ah-home"))
        .cloned()
        .collect();
    assert!(written.is_empty(), "{written:?}");
}
