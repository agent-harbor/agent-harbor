// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA7: resuming an archived session on an executor
//! (`specs/Fleet-Session-Archive.md` §5, the `AhrImportCapability` of
//! `specs/Agent-Session-Supervision.md` §7.3).
//!
//! The end-to-end tests run the whole path with real parts:
//!
//! 1. a synthetic Claude Code session is converted by the real
//!    `ah session import`, registered on a real in-process `ah-rest-server`
//!    (`POST /api/v1/sessions/import`, single-user mode, an API key, a real
//!    SQLite database and recordings directory) and its frames uploaded
//!    through `recording/append` and `recording/finalize`;
//! 2. the real `ah session resume <id> --agent claude-code|codex
//!    --non-interactive` downloads it, installs a native session in a
//!    temporary `CLAUDE_CONFIG_DIR` / `CODEX_HOME`, and runs the real
//!    `claude` / `codex` under the real `ah agent record` against the
//!    repository's scenario mock LLM (`llm-api-proxy test-server`, as
//!    Native-Session-Migration's M5 E2E does);
//! 3. the request the agent built must carry the archived history before the
//!    new turn — the first user message, the tool call's output and the last
//!    assistant text — and the continuation must be a new session on the
//!    server whose `continuesFrom` is the resumed one, with its recording
//!    uploaded and finalized.
//!
//! The other tests cover `ah session resume-ahr` per import mode (a native
//! session installed in its store and nowhere else; a structured-context file
//! written where `--output` says and nothing launched; agents without a
//! capability refused), the error paths of `ah session resume --agent` (an
//! unknown server session is named, an unsupported agent and another executor
//! are refused, an unreachable server is named) and that `--no-launch`
//! writes only the native session. Every `ah` runs with a temporary `HOME`,
//! `AH_HOME`, `TMPDIR`, `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, from an
//! unrelated working directory, so nothing reads or writes the operator's
//! `~/.claude` or `~/.codex`; the tests snapshot those temporary trees to
//! prove what was written.
//!
//! # Mocks
//!
//! * The model provider is the scenario mock LLM, a loopback
//!   `llm-api-proxy test-server` answering every request with one fixed line
//!   and logging the request bodies. It stands in for the Anthropic and
//!   OpenAI APIs, which a test must not call (cost, credentials,
//!   nondeterminism); what is judged is the request the real agent builds
//!   from the resumed session, which the mock records unchanged.
//! * Every proxy variable of the real `claude` points at a blocking proxy in
//!   this file that refuses everything, so a request for any host but the
//!   loopback mock fails visibly instead of leaving the machine.
//! * The tests that do not launch an agent pass `--target-version`, so they
//!   need no installed `claude` or `codex`; nothing is stubbed.
//!
//! The real-binary tests skip visibly (printed and recorded with
//! `ci-skip-tracker`) when `claude` or `codex` is not on `PATH`;
//! `AH_TEST_REQUIRE_REAL_CLAUDE=1` / `AH_TEST_REQUIRE_REAL_CODEX=1` turn the
//! skip into a failure. The suite is Unix-only (shebang-free, but it relies
//! on Unix process and path semantics shared with `session_migration_cli`).

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use failure_log::FailureLog;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SUITE: &str = "session-resume-archived";
const API_KEY: &str = "fsa7-test-api-key";
const NATIVE_SESSION: &str = "11111111-2222-4333-8444-555555555555";
const FIRST_MARKER: &str = "FSA7-FIRST-USER-7c1d";
const TOOL_MARKER: &str = "FSA7-TOOL-OUTPUT-2b9e";
const LAST_MARKER: &str = "FSA7-LAST-ASSISTANT-5f0a";
const THINKING_MARKER: &str = "FSA7-THINKING-0d3c";
const MOCK_REPLY: &str = "MIGRATED-SESSION-MOCK-REPLY";
const REQUIRE_REAL_CLAUDE_ENV: &str = "AH_TEST_REQUIRE_REAL_CLAUDE";
const REQUIRE_REAL_CODEX_ENV: &str = "AH_TEST_REQUIRE_REAL_CODEX";
const AH_RUN_TIMEOUT: Duration = Duration::from_secs(240);

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("ah").to_path_buf()
}

// ---------------------------------------------------------------------------
// The isolated environment
// ---------------------------------------------------------------------------

/// Temporary `HOME`, `AH_HOME`, `TMPDIR`, agent stores, an unrelated working
/// directory and the session's own working directory (a git repository, as
/// Codex expects).
struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
    claude_config: PathBuf,
    codex_home: PathBuf,
    unrelated_cwd: PathBuf,
    work: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        // Canonical, so the cwd recorded in the fixture is the one the agents
        // see (`/tmp` may be a symlink).
        let root = std::fs::canonicalize(tmp.path()).expect("canonical temp dir");
        let env = Self {
            home: root.join("home"),
            ah_home: root.join("ah-home"),
            tmpdir: root.join("tmp"),
            claude_config: root.join("claude-config"),
            codex_home: root.join("codex-home"),
            unrelated_cwd: root.join("unrelated"),
            work: root.join("work"),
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
            &env.work,
        ] {
            std::fs::create_dir_all(dir).expect("create env dir");
        }
        let git = Command::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(&env.work)
            .output()
            .expect("git init");
        assert!(git.status.success(), "git init: {git:?}");
        env
    }

    /// `ah <args>` in the environment, with `path` as `PATH` and `extra`
    /// variables (the agents' model endpoints).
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
            .env("TMPDIR", &self.tmpdir)
            .env("CLAUDE_CONFIG_DIR", &self.claude_config)
            .env("CODEX_HOME", &self.codex_home)
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        for (name, value) in extra {
            command.env(name, value);
        }
        let output = output_within(command, AH_RUN_TIMEOUT, &format!("ah {}", args.join(" ")));
        log.note(&format!("ah {}", args.join(" ")));
        log.output(label, &output);
        output
    }

    /// Every file under the temporary trees `ah` may write to, relative to
    /// the root, except the test's own fixtures.
    fn written_files(&self) -> BTreeSet<PathBuf> {
        let mut files = BTreeSet::new();
        for dir in [
            &self.home,
            &self.tmpdir,
            &self.claude_config,
            &self.codex_home,
            &self.unrelated_cwd,
            &self.work,
        ] {
            collect_files(dir, &mut files);
        }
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

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "expected JSON on stdout ({err}); got:\n{}",
            combined(output)
        )
    })
}

/// `PATH` with `binary`'s directory first, then the system directories (git
/// for Codex).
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

// ---------------------------------------------------------------------------
// The synthetic session and the test server
// ---------------------------------------------------------------------------

/// A Claude Code transcript recorded in `cwd`: a user turn, an assistant turn
/// with thinking, text and a tool call, the call's result, and a closing
/// assistant text. Synthetic: no real transcript content.
fn write_claude_fixture(dir: &Path, cwd: &Path) -> PathBuf {
    let record = |fields: Value| {
        let mut record = json!({
            "parentUuid": null, "isSidechain": false, "userType": "external",
            "cwd": cwd, "sessionId": NATIVE_SESSION, "version": "2.1.300",
            "gitBranch": "main",
        });
        for (key, value) in fields.as_object().expect("object") {
            record[key] = value.clone();
        }
        record.to_string()
    };
    let lines = [
        record(json!({
            "type": "user", "uuid": "u1", "timestamp": "2026-01-02T03:04:05.000Z",
            "message": {"role": "user", "content": format!("{FIRST_MARKER} list the files")},
        })),
        record(json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "timestamp": "2026-01-02T03:04:06.000Z",
            "message": {"role": "assistant", "model": "claude-synthetic-1", "content": [
                {"type": "thinking", "thinking": THINKING_MARKER, "signature": "sig"},
                {"type": "text", "text": "Listing them."},
                {"type": "tool_use", "id": "toolu_fsa7", "name": "Bash", "input": {"command": "ls"}},
            ]},
        })),
        record(json!({
            "type": "user", "uuid": "u2", "parentUuid": "a1",
            "timestamp": "2026-01-02T03:04:07.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_fsa7",
                 "content": [{"type": "text", "text": TOOL_MARKER}], "is_error": false},
            ]},
        })),
        record(json!({
            "type": "assistant", "uuid": "a2", "parentUuid": "u2",
            "timestamp": "2026-01-02T03:04:08.000Z",
            "message": {"role": "assistant", "model": "claude-synthetic-1",
                        "content": [{"type": "text", "text": format!("{LAST_MARKER} done.")}]},
        })),
    ];
    let path = dir.join(format!("{NATIVE_SESSION}.jsonl"));
    std::fs::create_dir_all(dir).expect("fixture dir");
    std::fs::write(&path, lines.join("\n") + "\n").expect("write fixture");
    path
}

/// Convert the fixture with the real `ah session import`; returns the AHR and
/// the JSON result.
fn import_fixture(env: &Env, log: &mut FailureLog) -> (PathBuf, PathBuf, Value) {
    let fixtures = env.root.join("fixtures");
    let native = write_claude_fixture(&fixtures.join("native"), &env.work);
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
    (native, ahr, stdout_json(&output))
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

fn authed(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    request.header("Authorization", format!("ApiKey {API_KEY}"))
}

/// Register the imported fixture on the server and upload its frames, as
/// FSA6's `ah session import --upload` will; returns the server session id.
async fn upload_imported(server: &TestServer, native: &Path, ahr: &Path, import: &Value) -> String {
    let client = reqwest::Client::new();
    let bytes = std::fs::read(native).expect("read native");
    let provenance = &import["provenance"];
    let registration = json!({
        "agent": "claude-code",
        "native_session_id": provenance["native_session_id"],
        "device_id": ah_device_id::DeviceId::random().as_str(),
        "origin_host": "fsa7-test-host",
        "cwd": provenance["cwd"],
        "agent_version": provenance["agent_version"],
        "converter_version": provenance["converter_version"],
        "native_len": bytes.len(),
        "native_sha256": hex::encode(Sha256::digest(&bytes)),
        "prefix_stable": true,
    });
    let response = authed(client.post(format!("{}/api/v1/sessions/import", server.url)))
        .json(&registration)
        .send()
        .await
        .expect("register");
    assert!(
        response.status().is_success(),
        "register: {:?}",
        response.text().await
    );
    let registered: Value = response.json().await.expect("registration JSON");
    let session_id = registered["session_id"].as_str().expect("session_id").to_string();
    // An imported session's uploads name the recording generation its
    // registration returned (FSA4's fence against a superseded upload).
    let generation = registered["recording_generation"]
        .as_u64()
        .expect("recording_generation")
        .to_string();

    let records = ah_recorder::AhrReader::new(ahr)
        .expect("open AHR")
        .read_all_records()
        .expect("read records");
    let mut body = Vec::new();
    for record in &records {
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).expect("encode record");
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(&bytes);
    }
    let response = authed(client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/append",
        server.url
    )))
    .header("Content-Type", "application/vnd.ah.ahr-frames")
    .header("X-AH-Last-Event-Seq", records.len().to_string())
    .header("X-AH-Frame-Count", records.len().to_string())
    .header(
        ah_rest_api_contract::RECORDING_GENERATION_HEADER,
        &generation,
    )
    .body(body)
    .send()
    .await
    .expect("append");
    assert!(
        response.status().is_success(),
        "append: {:?}",
        response.text().await
    );
    let response = authed(client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/finalize",
        server.url
    )))
    .header(
        ah_rest_api_contract::RECORDING_GENERATION_HEADER,
        &generation,
    )
    .json(&json!({"final_event_seq": records.len()}))
    .send()
    .await
    .expect("finalize");
    assert!(
        response.status().is_success(),
        "finalize: {:?}",
        response.text().await
    );
    session_id
}

async fn get_session(server: &TestServer, session_id: &str) -> Value {
    let response =
        authed(reqwest::Client::new().get(format!("{}/api/v1/sessions/{session_id}", server.url)))
            .send()
            .await
            .expect("get session");
    assert!(response.status().is_success(), "get {session_id}");
    response.json().await.expect("session JSON")
}

async fn session_count(server: &TestServer) -> usize {
    let response =
        authed(reqwest::Client::new().get(format!("{}/api/v1/sessions?all=true", server.url)))
            .send()
            .await
            .expect("list sessions");
    let listed: Value = response.json().await.expect("list JSON");
    listed["items"]
        .as_array()
        .unwrap_or_else(|| panic!("a session list: {listed}"))
        .len()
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

// ---------------------------------------------------------------------------
// The scenario mock LLM and the blocking proxy
// ---------------------------------------------------------------------------

struct ScenarioMockLlm {
    child: std::process::Child,
    url: String,
    request_log: PathBuf,
}

impl ScenarioMockLlm {
    fn start(dir: &Path, agent_type: &str) -> Self {
        let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/scenarios/session/migrated_session_resume_probe.yaml");
        assert!(scenario.is_file(), "scenario {} exists", scenario.display());
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let request_log = dir.join(format!("mock-llm-{agent_type}-requests.json"));
        let child = Command::new(ah_agents::test_utils::llm_api_proxy_bin())
            .args([
                "test-server",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .arg("--scenario-file")
            .arg(&scenario)
            .args(["--agent-type", agent_type, "--log-body", "--request-log"])
            .arg(&request_log)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start llm-api-proxy test-server");
        let mock = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            request_log,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while ureq::get(&format!("{}/health", mock.url)).call().is_err() {
            assert!(std::time::Instant::now() < deadline, "mock LLM not healthy");
            std::thread::sleep(Duration::from_millis(100));
        }
        mock
    }

    /// Every logged request body.
    fn bodies(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.request_log).unwrap_or_default();
        serde_json::Deserializer::from_str(&text)
            .into_iter::<Value>()
            .map_while(Result::ok)
            .map(|entry| entry["body"].clone())
            .filter(|body| !body.is_null())
            .collect()
    }
}

impl Drop for ScenarioMockLlm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A proxy that refuses everything and counts what reached it.
struct BlockingProxy {
    url: String,
    attempts: Arc<std::sync::Mutex<Vec<String>>>,
}

impl BlockingProxy {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind proxy");
        let url = format!("http://{}", listener.local_addr().expect("proxy addr"));
        let attempts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = attempts.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                use std::io::{Read, Write};
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut head = [0u8; 256];
                let read = stream.read(&mut head).unwrap_or(0);
                let line = String::from_utf8_lossy(&head[..read])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                recorded.lock().expect("proxy log").push(line);
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        Self { url, attempts }
    }

    fn attempts(&self) -> Vec<String> {
        self.attempts.lock().expect("proxy log").clone()
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("NO_PROXY", "127.0.0.1,localhost".to_string()),
            ("no_proxy", "127.0.0.1,localhost".to_string()),
        ];
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            env.push((name, self.url.clone()));
        }
        env
    }
}

fn strings_in(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text.as_str()],
        Value::Array(items) => items.iter().flat_map(strings_in).collect(),
        Value::Object(map) => map.values().flat_map(strings_in).collect(),
        _ => Vec::new(),
    }
}

/// The real binary named `name`, or a visible skip.
fn real_binary_or_skip(name: &str, require_env: &str, test: &str) -> Option<PathBuf> {
    if name == "claude" {
        if let Some(obstacle) = ah_agents::claude_code::session_verify::managed_settings_obstacle()
        {
            return skip(
                test,
                require_env,
                &format!(
                    "{obstacle}, which could route the real `claude` away from the local mock"
                ),
            );
        }
    }
    match which::which(name) {
        Ok(path) => Some(path),
        Err(_) => skip(
            test,
            require_env,
            &format!("the real `{name}` is not on PATH; this test runs it against a local mock"),
        ),
    }
}

fn skip(test: &str, require_env: &str, why: &str) -> Option<PathBuf> {
    let reason = format!("SKIPPED {test}: {why}. Set {require_env}=1 to make this a failure.");
    assert!(std::env::var(require_env).as_deref() != Ok("1"), "{reason}");
    let _ = std::io::Write::write_all(
        &mut std::io::stderr().lock(),
        format!("{reason}\n").as_bytes(),
    );
    ci_skip_tracker::record_skipped_test(test, &reason);
    None
}

/// The continuation is a new session of the server that continues the
/// resumed one, and its recording was uploaded and finalized.
async fn assert_continuation(server: &TestServer, source: &str, result: &Value) {
    let continuation = &result["continuation"];
    let continuation_id = continuation["session_id"].as_str().expect("continuation id");
    assert_ne!(continuation_id, source, "the continuation is a new session");
    assert_eq!(continuation["continues_from"], source);
    let session = get_session(server, continuation_id).await;
    assert_eq!(
        session["continuesFrom"], source,
        "the server links the continuation: {session}"
    );
    assert!(
        continuation["uploaded_frames"].as_u64().unwrap_or(0) > 0,
        "the continuation's recording was uploaded: {result}"
    );
    let response = authed(reqwest::Client::new().get(format!(
        "{}/api/v1/sessions/{continuation_id}/recording?format=ahr",
        server.url
    )))
    .send()
    .await
    .expect("download continuation");
    assert!(response.status().is_success());
    let bytes = response.bytes().await.expect("bytes");
    let recorded = std::fs::read(result["run"]["recording"].as_str().unwrap_or_default());
    // The local copy is in the command's temporary directory, gone after a
    // successful registration; the server's copy holds the uploaded frames.
    assert!(recorded.is_err(), "the temporary recording was cleaned up");
    assert!(
        !bytes.is_empty(),
        "the server holds the continuation's recording"
    );
}

/// After a launch, the native session is where it belongs and nowhere else:
/// the only session file (`*.jsonl`) new under `store` is `installed`, no
/// `*.jsonl` or `*.ahr` is new outside the agent's own home (where the agent
/// keeps state of its own, such as Codex's plugin checkouts), and neither the session's
/// working directory nor the directory the command ran in gained a file.
/// The agents' own state (Claude Code's `.claude.json`, Codex's databases and
/// skills, both under their homes) and `ah`'s log are theirs, not sessions,
/// and are not judged here; the `--no-launch` and `resume-ahr` tests pin that
/// ah writes nothing but the session.
fn assert_sessions_only_in_the_store(
    env: &Env,
    before: &BTreeSet<PathBuf>,
    agent_home: &Path,
    store: &Path,
    installed: &Path,
) {
    let new_files: Vec<PathBuf> =
        env.written_files().difference(before).map(|path| env.root.join(path)).collect();
    let is_session =
        |path: &PathBuf| path.extension().is_some_and(|ext| ext == "jsonl" || ext == "ahr");
    let sessions_in_store: Vec<&PathBuf> = new_files
        .iter()
        .filter(|path| path.starts_with(store) && is_session(path))
        .collect();
    assert_eq!(
        sessions_in_store,
        vec![&installed.to_path_buf()],
        "{new_files:?}"
    );
    let elsewhere: Vec<&PathBuf> = new_files
        .iter()
        .filter(|path| {
            (!path.starts_with(agent_home) && is_session(path))
                || path.starts_with(&env.work)
                || path.starts_with(&env.unrelated_cwd)
        })
        .collect();
    assert!(
        elsewhere.is_empty(),
        "written outside the store: {elsewhere:?}"
    );
}

// ---------------------------------------------------------------------------
// End to end
// ---------------------------------------------------------------------------

/// FSA7 verification, Claude Code: the imported session, resumed from the
/// server with the real `claude`, reaches the model with its whole history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_imported_claude_session_resumes_in_real_claude_with_its_history() {
    let test = "e2e_imported_claude_session_resumes_in_real_claude_with_its_history";
    let Some(claude) = real_binary_or_skip("claude", REQUIRE_REAL_CLAUDE_ENV, test) else {
        return;
    };
    let env = Arc::new(Env::new());
    let mut log = FailureLog::new(SUITE, "e2e-claude");
    let (native, ahr, import) = import_fixture(&env, &mut log);
    let server = start_server().await;
    let source = upload_imported(&server, &native, &ahr, &import).await;
    let before = env.written_files();

    let mock = ScenarioMockLlm::start(&env.root, "claude");
    let proxy = BlockingProxy::start();
    let probe = format!("FSA7-PROBE-{}", uuid::Uuid::new_v4().simple());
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
    let (output, _log) = ah_async(
        &env,
        log,
        "resume-claude",
        [
            "--json",
            "session",
            "resume",
            &source,
            "--server",
            &server.url,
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
    assert!(output.status.success(), "resume: {}", combined(&output));
    assert!(
        combined(&output).contains(MOCK_REPLY),
        "claude talked to the mock"
    );
    let result = stdout_json(&output);

    // The request claude built from the resumed session: the history before
    // the probe, with the first user message, the tool call's output in a
    // tool_result block, and the closing assistant text.
    let bodies = mock.bodies();
    let history = bodies
        .iter()
        .filter_map(|body| body["messages"].as_array())
        .find_map(|messages| {
            let at = messages
                .iter()
                .position(|m| strings_in(m).iter().any(|text| text.contains(&probe)))?;
            Some(messages[..at].to_vec())
        })
        .unwrap_or_else(|| panic!("a request carries the probe: {bodies:?}"));
    let has = |needle: &str| {
        history
            .iter()
            .any(|message| strings_in(message).iter().any(|text| text.contains(needle)))
    };
    assert!(has(FIRST_MARKER), "first user message in {history:?}");
    assert!(has(LAST_MARKER), "last assistant text in {history:?}");
    let tool_result = history
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("a tool_result in {history:?}"));
    assert!(
        strings_in(&tool_result["content"])
            .iter()
            .any(|text| text.contains(TOOL_MARKER)),
        "the tool call's output is its result: {tool_result}"
    );
    let tool_use_id = &tool_result["tool_use_id"];
    assert!(
        history
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .any(|block| block["type"] == "tool_use" && &block["id"] == tool_use_id),
        "the result answers a call of the same history"
    );
    assert_eq!(
        proxy.attempts(),
        Vec::<String>::new(),
        "claude reached no other host"
    );

    assert_continuation(&server, &source, &result).await;

    // The one session in the store is the installed one (into which claude
    // also recorded the new turn), and no session went anywhere else.
    let installed = PathBuf::from(result["path"].as_str().expect("path"));
    assert!(installed.starts_with(env.claude_config.join("projects")));
    assert_sessions_only_in_the_store(
        &env,
        &before,
        &env.claude_config,
        &env.claude_config.join("projects"),
        &installed,
    );
}

/// FSA7 verification, Codex: the same session resumed in the real `codex`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_imported_claude_session_resumes_in_real_codex_with_its_history() {
    let test = "e2e_imported_claude_session_resumes_in_real_codex_with_its_history";
    let Some(codex) = real_binary_or_skip("codex", REQUIRE_REAL_CODEX_ENV, test) else {
        return;
    };
    let env = Arc::new(Env::new());
    let mut log = FailureLog::new(SUITE, "e2e-codex");
    let (native, ahr, import) = import_fixture(&env, &mut log);
    let server = start_server().await;
    let source = upload_imported(&server, &native, &ahr, &import).await;

    let mock = ScenarioMockLlm::start(&env.root, "codex");
    // Codex's model endpoint: the mock, through a provider of its own.
    std::fs::write(
        env.codex_home.join("config.toml"),
        format!(
            "model = \"test-model\"\nmodel_provider = \"agent_harbor\"\n\
             [model_providers.agent_harbor]\nname = \"agent_harbor\"\n\
             base_url = \"{}/v1\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n\
             [features]\nresponses_websockets = false\nresponses_websockets_v2 = false\n",
            mock.url
        ),
    )
    .expect("write codex config");
    let before = env.written_files();
    let probe = format!("FSA7-PROBE-{}", uuid::Uuid::new_v4().simple());
    let (output, _log) = ah_async(
        &env,
        log,
        "resume-codex",
        [
            "--json",
            "session",
            "resume",
            &source,
            "--server",
            &server.url,
            "--api-key",
            API_KEY,
            "--agent",
            "codex",
            "--non-interactive",
            "--message",
            &probe,
        ]
        .map(str::to_string)
        .to_vec(),
        path_with(Some(&codex)),
        vec![("OPENAI_API_KEY", "test-fsa7-key".to_string())],
    )
    .await;
    assert!(output.status.success(), "resume: {}", combined(&output));
    assert!(
        combined(&output).contains(MOCK_REPLY),
        "codex talked to the mock"
    );
    let result = stdout_json(&output);

    let bodies = mock.bodies();
    let request = bodies
        .iter()
        .find(|body| strings_in(body).iter().any(|text| text.contains(&probe)))
        .unwrap_or_else(|| panic!("a request carries the probe: {bodies:?}"));
    let input = request["input"].as_array().expect("a Responses API input");
    let position = |needle: &str| {
        input
            .iter()
            .position(|item| strings_in(item).iter().any(|text| text.contains(needle)))
    };
    let probe_at = position(&probe).expect("probe");
    for marker in [FIRST_MARKER, TOOL_MARKER, LAST_MARKER] {
        let at = position(marker).unwrap_or_else(|| panic!("{marker} in {input:?}"));
        assert!(at < probe_at, "{marker} is history before the new turn");
    }
    assert!(
        input.iter().any(|item| item["type"] == "function_call_output"
            && strings_in(item).iter().any(|text| text.contains(TOOL_MARKER))),
        "the tool output is a function_call_output: {input:?}"
    );

    assert_continuation(&server, &source, &result).await;
    let installed = PathBuf::from(result["path"].as_str().expect("path"));
    assert!(installed.starts_with(env.codex_home.join("sessions")));
    assert_sessions_only_in_the_store(
        &env,
        &before,
        &env.codex_home,
        &env.codex_home.join("sessions"),
        &installed,
    );
}

// ---------------------------------------------------------------------------
// resume-ahr per import mode
// ---------------------------------------------------------------------------

fn claude_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("read session")
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect()
}

/// `native`: Claude Code and Codex sessions are installed in their stores
/// under a fresh ID, with the history as the agents read it (the tool output
/// is the call's result, assistant text is text, thinking is thinking), and
/// nothing else is written.
#[test]
fn resume_ahr_installs_native_sessions_in_their_stores_only() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "resume-ahr-native");
    let (_, ahr, _) = import_fixture(&env, &mut log);
    let ahr = ahr.to_str().expect("utf-8").to_string();

    let before = env.written_files();
    let output = env.ah(
        &mut log,
        "claude",
        &[
            "--json",
            "session",
            "resume-ahr",
            &ahr,
            "--agent",
            "claude-code",
            "--no-launch",
            "--target-version",
            "2.1.300",
        ],
        &path_with(None),
        &[],
    );
    assert!(output.status.success(), "{}", combined(&output));
    let result = stdout_json(&output);
    assert_eq!(result["mode"], "native");
    assert_eq!(result["installed"], true);
    assert!(result["run"].is_null(), "--no-launch launches nothing");
    let id = result["native_session_id"].as_str().expect("id");
    assert_ne!(id, NATIVE_SESSION, "a fresh ID, never the original's");
    let installed = PathBuf::from(result["path"].as_str().expect("path"));
    assert_eq!(
        installed.file_name().unwrap().to_str(),
        Some(&*format!("{id}.jsonl"))
    );
    assert!(installed.starts_with(env.claude_config.join("projects")));
    assert_eq!(
        result["resume_command"],
        format!("cd '{}' && claude --resume {id}", env.work.display())
    );
    assert_eq!(result["coverage"]["paired_tool_results"], 1);
    assert_eq!(result["coverage"]["unpaired_tool_results"], 0);

    let records = claude_records(&installed);
    let blocks: Vec<&Value> = records
        .iter()
        .filter_map(|record| record["message"]["content"].as_array())
        .flatten()
        .collect();
    let tool_use = blocks.iter().find(|b| b["type"] == "tool_use").expect("tool_use");
    let tool_result = blocks.iter().find(|b| b["type"] == "tool_result").expect("tool_result");
    assert_eq!(
        tool_result["tool_use_id"], tool_use["id"],
        "the result answers its call"
    );
    assert!(strings_in(&tool_result["content"]).iter().any(|t| t.contains(TOOL_MARKER)));
    assert_eq!(
        blocks.iter().filter(|b| b["type"] == "tool_result").count(),
        1,
        "no empty result and no orphan beside it"
    );
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "text"
                && b["text"].as_str().is_some_and(|t| t.contains(LAST_MARKER))),
        "assistant text stays text: {blocks:?}"
    );
    assert!(
        !blocks.iter().any(|b| b["type"] == "thinking"
            && b["thinking"].as_str().is_some_and(|t| t.contains(LAST_MARKER))),
        "assistant text is not thinking"
    );

    let output = env.ah(
        &mut log,
        "codex",
        &[
            "--json",
            "session",
            "resume-ahr",
            &ahr,
            "--agent",
            "codex",
            "--no-launch",
            "--target-version",
            "0.162.1",
        ],
        &path_with(None),
        &[],
    );
    assert!(output.status.success(), "{}", combined(&output));
    let result = stdout_json(&output);
    assert_eq!(result["mode"], "native");
    let thread = result["native_session_id"].as_str().expect("thread");
    let rollout = PathBuf::from(result["path"].as_str().expect("path"));
    assert!(rollout.starts_with(env.codex_home.join("sessions")));
    assert!(
        rollout
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&format!("-{thread}.jsonl"))),
        "{rollout:?}"
    );
    let text = std::fs::read_to_string(&rollout).expect("rollout");
    for marker in [FIRST_MARKER, TOOL_MARKER, LAST_MARKER] {
        assert!(text.contains(marker), "{marker} in the rollout");
    }

    let new_files: Vec<_> = env.written_files().difference(&before).cloned().collect();
    assert_eq!(
        new_files,
        vec![
            installed.strip_prefix(&env.root).unwrap().to_path_buf(),
            rollout.strip_prefix(&env.root).unwrap().to_path_buf(),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>(),
        "only the two installed sessions were written"
    );

    // The same ID again is refused; nothing is replaced.
    let output = env.ah(
        &mut log,
        "claude-again",
        &[
            "session",
            "resume-ahr",
            &ahr,
            "--agent",
            "claude-code",
            "--no-launch",
            "--target-version",
            "2.1.300",
            "--session-id",
            id,
        ],
        &path_with(None),
        &[],
    );
    assert!(!output.status.success());
    assert!(
        combined(&output).contains("already exists"),
        "{}",
        combined(&output)
    );
}

/// `structured_context`: the other writer agents get their session file
/// where `--output` says, nothing is installed or launched, and the launch
/// flags are refused.
#[test]
fn resume_ahr_writes_structured_context_files_and_launches_nothing() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "resume-ahr-structured");
    let (_, ahr, _) = import_fixture(&env, &mut log);
    let ahr = ahr.to_str().expect("utf-8").to_string();
    let out = env.root.join("structured");
    std::fs::create_dir_all(&out).expect("out dir");
    let before = env.written_files();
    for agent in ["goose", "opencode", "gemini", "qwen", "grok"] {
        // One directory each: several of them keep the source's session ID.
        let out = out.join(agent);
        std::fs::create_dir_all(&out).expect("agent out dir");
        let output = env.ah(
            &mut log,
            agent,
            &[
                "--json",
                "session",
                "resume-ahr",
                &ahr,
                "--agent",
                agent,
                "--output",
                out.to_str().unwrap(),
            ],
            &path_with(None),
            &[],
        );
        assert!(output.status.success(), "{agent}: {}", combined(&output));
        let result = stdout_json(&output);
        assert_eq!(result["mode"], "structured_context", "{agent}");
        assert_eq!(result["installed"], false, "{agent}");
        assert!(result["run"].is_null(), "{agent}: nothing launched");
        assert!(result["resume_command"].is_null(), "{agent}");
        let path = PathBuf::from(result["path"].as_str().expect("path"));
        assert!(
            path.starts_with(&out) && path.is_file(),
            "{agent}: {path:?}"
        );
    }
    assert_eq!(
        env.written_files(),
        before,
        "no agent store, home or temporary directory was written"
    );
    let output = env.ah(
        &mut log,
        "goose-prompt",
        &[
            "session",
            "resume-ahr",
            &ahr,
            "--agent",
            "goose",
            "--output",
            out.to_str().unwrap(),
            "--prompt",
            "go on",
        ],
        &path_with(None),
        &[],
    );
    assert!(!output.status.success());
    assert!(
        combined(&output).contains("structured_context"),
        "{}",
        combined(&output)
    );
}

/// Agents that cannot continue anything a writer produces are refused before
/// anything is written, naming those that can.
#[test]
fn resume_ahr_refuses_agents_without_a_capability() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "resume-ahr-unsupported");
    let (_, ahr, _) = import_fixture(&env, &mut log);
    let before = env.written_files();
    for agent in ["anti-gravity", "cursor", "copilot"] {
        let output = env.ah(
            &mut log,
            agent,
            &[
                "session",
                "resume-ahr",
                ahr.to_str().unwrap(),
                "--agent",
                agent,
            ],
            &path_with(None),
            &[],
        );
        assert!(!output.status.success(), "{agent}");
        let text = combined(&output);
        assert!(text.contains("cannot resume an AHR"), "{agent}: {text}");
        assert!(text.contains("claude-code or codex"), "{agent}: {text}");
    }
    assert_eq!(env.written_files(), before);
}

// ---------------------------------------------------------------------------
// ah session resume --agent: error paths and --no-launch
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_from_the_server_names_unknown_sessions_and_refuses_what_it_cannot_do() {
    let env = Arc::new(Env::new());
    let server = start_server().await;
    let before = env.written_files();
    let log = FailureLog::new(SUITE, "resume-errors");
    let unknown = "00000000-dead-4bee-8f00-000000000000";
    let base = |extra: &[&str]| -> Vec<String> {
        let mut args = vec![
            "session",
            "resume",
            unknown,
            "--server",
            &server.url,
            "--api-key",
            API_KEY,
        ];
        args.extend_from_slice(extra);
        args.into_iter().map(str::to_string).collect()
    };
    let (output, log) = ah_async(
        &env,
        log,
        "unknown",
        base(&["--agent", "claude-code", "--target-version", "2.1.300"]),
        path_with(None),
        vec![],
    )
    .await;
    assert!(!output.status.success());
    let text = combined(&output);
    assert!(
        text.contains(&format!(
            "session {unknown} was not found on {}",
            server.url
        )),
        "{text}"
    );

    let (output, log) = ah_async(
        &env,
        log,
        "goose",
        base(&["--agent", "goose"]),
        path_with(None),
        vec![],
    )
    .await;
    assert!(!output.status.success());
    let text = combined(&output);
    assert!(text.contains("invalid value 'goose'"), "{text}");
    assert!(
        text.contains("claude-code") && text.contains("codex"),
        "{text}"
    );

    let (output, log) = ah_async(
        &env,
        log,
        "executor",
        base(&["--agent", "codex", "--executor", "gpu-server-002"]),
        path_with(None),
        vec![],
    )
    .await;
    assert!(!output.status.success());
    assert!(
        combined(&output).contains("--executor gpu-server-002"),
        "{}",
        combined(&output)
    );

    // Nothing listens on this port.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
    let closed_url = format!("http://{}", closed.local_addr().expect("addr"));
    drop(closed);
    let (output, _log) = ah_async(
        &env,
        log,
        "unreachable",
        vec![
            "session",
            "resume",
            unknown,
            "--server",
            &closed_url,
            "--api-key",
            API_KEY,
            "--agent",
            "claude-code",
            "--target-version",
            "2.1.300",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        path_with(None),
        vec![],
    )
    .await;
    assert!(!output.status.success());
    let text = combined(&output);
    assert!(
        text.contains(&format!("cannot reach the server {closed_url}")),
        "{text}"
    );

    assert_eq!(
        env.written_files(),
        before,
        "a refused resume writes nothing"
    );
}

/// `--no-launch` downloads, installs the native session in the store and
/// stops: no continuation is registered, and nothing but the session is
/// written (the downloaded recording's temporary directory is removed).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_from_the_server_without_launch_installs_only_the_session() {
    let env = Arc::new(Env::new());
    let mut log = FailureLog::new(SUITE, "resume-no-launch");
    let (native, ahr, import) = import_fixture(&env, &mut log);
    let server = start_server().await;
    let source = upload_imported(&server, &native, &ahr, &import).await;
    let sessions = session_count(&server).await;
    let before = env.written_files();
    let (output, _log) = ah_async(
        &env,
        log,
        "no-launch",
        [
            "--json",
            "session",
            "resume",
            &source,
            "--server",
            &server.url,
            "--api-key",
            API_KEY,
            "--agent",
            "claude-code",
            "--no-launch",
            "--target-version",
            "2.1.300",
        ]
        .map(str::to_string)
        .to_vec(),
        path_with(None),
        vec![],
    )
    .await;
    assert!(output.status.success(), "{}", combined(&output));
    let result = stdout_json(&output);
    assert_eq!(result["source_session_id"], source);
    assert_eq!(result["executor"], "local");
    assert!(result["continuation"].is_null() && result["run"].is_null());
    let installed = PathBuf::from(result["path"].as_str().expect("path"));
    let text = std::fs::read_to_string(&installed).expect("installed");
    for marker in [FIRST_MARKER, TOOL_MARKER, LAST_MARKER] {
        assert!(
            text.contains(marker),
            "{marker} from the server's recording"
        );
    }
    let new_files: Vec<_> = env.written_files().difference(&before).cloned().collect();
    assert_eq!(
        new_files,
        vec![installed.strip_prefix(&env.root).unwrap().to_path_buf()]
    );
    assert_eq!(
        session_count(&server).await,
        sessions,
        "no continuation registered"
    );
}
