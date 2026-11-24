// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Check that the installed `claude` really loads a migrated session
//! (`specs/Native-Session-Migration.md` R5 `--verify`, trap T10).
//!
//! Claude Code's transcript format is internal and changes between releases,
//! so the only reliable judge of whether a converted file resumes is the
//! `claude` that will resume it. [`verify_claude_resume`] runs it the way R5
//! names, non-interactively and without persisting anything:
//!
//! ```text
//! claude -p --resume <id> --fork-session --no-session-persistence <probe>
//! ```
//!
//! and decides from what `claude` itself does, never from what a model
//! answers:
//!
//! 1. The session bytes are installed into a **temporary** Claude Code store
//!    (same `projects/<slug>/<id>.jsonl` placement as the real install, via
//!    [`ClaudeSessionStore::install`]), and `claude` runs with that store as
//!    `CLAUDE_CONFIG_DIR` and a temporary `HOME`. The operator's own Claude
//!    Code state (`.claude.json`, settings, hooks, MCP servers, keychain
//!    credentials) is neither read nor changed, and a dry run can be verified
//!    without installing anything.
//! 2. `claude`'s model endpoint (`ANTHROPIC_BASE_URL`) is a loopback HTTP
//!    endpoint served here, which records each Messages API request and
//!    answers it with a fixed one-word reply. Nothing is sent to a model, and
//!    the request `claude` builds after resuming shows exactly which history
//!    it loaded from the file.
//! 3. The verification passes when `claude` exits successfully **and** a
//!    request it sent carries both the session's first and its last message
//!    (excerpts taken from the installed bytes, [`session_markers`]). Exit
//!    status alone is not enough: Claude Code 2.1.300 resumes a file whose
//!    first entries were lost and simply sends the rest (checked while
//!    writing this module), and reports a missing session with `No
//!    conversation found with session ID` and exit 1.
//!
//! Hardening, because the endpoint redirection must win over anything that
//! could route `claude` elsewhere, and history must never leave the machine:
//!
//! - The child gets a cleared environment (only `PATH`, locale and temp-dir
//!   variables pass through) plus a dummy API key, so no credential or
//!   provider routing (`ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_USE_BEDROCK`,
//!   AWS/Vertex variables, ...) of the operator reaches it.
//! - `--setting-sources ""` and `--settings` carrying the endpoint override
//!   the project settings of the session's working directory (Claude Code
//!   applies a project's `settings.json` `env` over the process environment;
//!   `--settings` takes precedence over it). The installed `claude` must list
//!   at least one of them in `--help`, or verification is refused -- and a
//!   `--help` that could not be run at all is refused as that, not as a
//!   `claude` too old for the flags. `--bare`
//!   (no hooks, keychain or CLAUDE.md discovery) and `--strict-mcp-config` are
//!   added when listed.
//! - Every proxy variable points at a blocking proxy served here (loopback
//!   excepted through `NO_PROXY`): a request `claude` sends anywhere but the
//!   loopback endpoint is refused with HTTP 403 before any body is forwarded,
//!   and verification fails naming where it tried to go.
//! - Administrator-managed settings cannot be switched off. Before running,
//!   the managed settings files (and, on macOS, the managed preferences) are
//!   read; when they set model routing, credentials or proxies in `env`, or
//!   cannot be read, verification is refused without running `claude`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_proc_contain::bounded_output::BoundedOutputError;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::Serialize;
use serde_json::{Value, json};

use super::installed_version::{self, claude_on_path};
use super::session_store::ClaudeSessionStore;

/// How long the resumed `claude` may run before it is killed and the
/// verification fails ([`ClaudeVerifyError::TimedOut`]). Loading even a large
/// transcript takes seconds; the endpoint answers at once.
pub const CLAUDE_VERIFY_TIMEOUT: Duration = Duration::from_secs(180);

/// How long `claude --help` (the hardening-flag probe) may take, capped by
/// the budget the caller gave the whole verification.
const HELP_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// The fixed reply the loopback endpoint gives every request.
pub const VERIFY_REPLY: &str = "OK";

/// The API key the resumed `claude` presents to the loopback endpoint. It is
/// not a credential.
const DUMMY_API_KEY: &str = "sk-ant-ah-session-verify-not-a-real-key";

/// How many characters of a message identify it.
const MARKER_CHARS: usize = 80;

/// Variables passed through from ah's environment to the resumed `claude`;
/// everything else (credentials, provider routing such as
/// `CLAUDE_CODE_USE_BEDROCK`, proxies, `ANTHROPIC_*`) is dropped.
const PASSED_ENV: &[&str] = &[
    "PATH",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "USER",
    "LOGNAME",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
];

/// Proxy variables the resumed `claude` gets, all pointing at the blocking
/// proxy (Claude Code honors them; `NO_PROXY` exempts the loopback endpoint).
const PROXY_ENV: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// The hosts the resumed `claude` may reach directly.
const NO_PROXY_HOSTS: &str = "127.0.0.1,localhost";

/// Where administrator-managed Claude Code settings live, per platform
/// (code.claude.com/docs/en/settings, "Settings files"): a
/// `managed-settings.json` file and a `managed-settings.d/` directory of
/// JSON drop-ins. On macOS, MDM-delivered preferences are also read
/// ([`ah_recorder::claude_code_settings::MANAGED_PREFERENCES_FILE`] under `/Library/Managed Preferences`).
#[cfg(target_os = "macos")]
const MANAGED_SETTINGS_DIRS: &[&str] = &["/Library/Application Support/ClaudeCode"];
#[cfg(all(unix, not(target_os = "macos")))]
const MANAGED_SETTINGS_DIRS: &[&str] = &["/etc/claude-code"];
#[cfg(windows)]
const MANAGED_SETTINGS_DIRS: &[&str] =
    &[r"C:\Program Files\ClaudeCode", r"C:\ProgramData\ClaudeCode"];

/// Why a session did not verify.
#[derive(Debug, thiserror::Error)]
pub enum ClaudeVerifyError {
    #[error("`claude` was not found on PATH, so the session cannot be verified")]
    NotFound,

    #[error(
        "the converted session holds no user or assistant message with text, so there is no \
         history to check"
    )]
    NoMessages,

    #[error(
        "the installed `{}` lists neither --settings nor --setting-sources in its --help, so \
         project settings in the session's working directory could route it away from ah's \
         loopback endpoint; verification refused (update Claude Code, or migrate without \
         --verify)",
        .binary.display()
    )]
    Unsupported { binary: PathBuf },

    #[error(
        "`{} --help` could not be run, so whether it supports --settings or --setting-sources \
         is unknown ({}); verification refused, nothing was run (retry, or migrate without \
         --verify)",
        .binary.display(),
        .reason
    )]
    HelpProbe { binary: PathBuf, reason: String },

    #[error(
        "administrator-managed Claude Code settings in {} {}, which could route claude away \
         from ah's loopback endpoint and send the session there; verification refused, nothing \
         was run (migrate without --verify)",
        .source_path.display(),
        .reason
    )]
    ManagedSettings {
        source_path: PathBuf,
        reason: String,
    },

    #[error(
        "claude tried to reach {} instead of ah's loopback endpoint (something in its \
         configuration routes it elsewhere); ah's blocking proxy refused it, so nothing was sent \
         there, but the session is not verified{}",
        .targets.join(", "),
        output_note(.output)
    )]
    Blocked {
        targets: Vec<String>,
        output: String,
    },

    #[error("the session's working directory {} does not exist, and claude resumes a session in it", .0.display())]
    MissingCwd(PathBuf),

    #[error("preparing the verification failed: {0}")]
    Setup(String),

    #[error("failed to run `{}`: {source}", .binary.display())]
    Spawn {
        binary: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The resumed `claude` ran past the timeout (a Claude Code that hangs
    /// on resume, as 2.1.195 does on a session with an assistant record that
    /// lacks `message.model`); it was killed.
    #[error(
        "`{}` did not finish resuming the session within {}s, so it was stopped; the session is \
         not verified",
        .binary.display(),
        .timeout.as_secs()
    )]
    TimedOut { binary: PathBuf, timeout: Duration },

    #[error(
        "claude did not find the session (\"No conversation found\"): the file name, the \
         sessionId inside it or its placement is wrong{}",
        output_note(.output)
    )]
    NotFoundByClaude { output: String },

    #[error("claude failed to resume the session ({status}){}", output_note(.output))]
    Failed { status: String, output: String },

    #[error(
        "claude exited successfully but sent no model request to the verification endpoint, so \
         it is unknown what it loaded{}",
        output_note(.output)
    )]
    NoRequest { output: String },

    #[error(
        "claude resumed the session but did not load all of its history: {} request(s) reached \
         the verification endpoint and none carried {}",
        .requests,
        .missing.join(" and ")
    )]
    HistoryNotLoaded {
        requests: usize,
        missing: Vec<String>,
    },
}

fn output_note(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let tail: Vec<&str> = trimmed.lines().rev().take(3).collect();
    let tail: String = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    format!(": {}", tail.chars().take(400).collect::<String>())
}

/// Excerpts that identify the first and the last message of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionMarkers {
    /// The start of the first user or assistant message that has text.
    pub first_message: String,
    /// The start of the last one.
    pub last_message: String,
    /// User and assistant messages in the file (main chain, sidechains and
    /// meta entries excluded).
    pub message_count: usize,
}

/// The first and last message of a Claude Code session file, as excerpts of
/// their text: a user or assistant entry's string content, its first text
/// block, or a tool result's text. Entries with only tool calls or thinking
/// have no text and are skipped. Lines that are not JSON are skipped, as
/// Claude Code skips them.
pub fn session_markers(bytes: &[u8]) -> Option<SessionMarkers> {
    let text = String::from_utf8_lossy(bytes);
    let mut first = None;
    let mut last = None;
    let mut message_count = 0;
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = entry.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("user" | "assistant"))
            || entry.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        message_count += 1;
        if let Some(excerpt) = message_text(message).map(|text| excerpt(&text)) {
            if excerpt.is_empty() {
                continue;
            }
            if first.is_none() {
                first = Some(excerpt.clone());
            }
            last = Some(excerpt);
        }
    }
    Some(SessionMarkers {
        first_message: first?,
        last_message: last?,
        message_count,
    })
}

/// The text a message carries, if any.
fn message_text(message: &Value) -> Option<String> {
    match message.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => blocks.iter().find_map(block_text),
        _ => None,
    }
}

fn block_text(block: &Value) -> Option<String> {
    match block.get("type").and_then(Value::as_str)? {
        "text" => block.get("text").and_then(Value::as_str).map(str::to_string),
        "tool_result" => match block.get("content")? {
            Value::String(text) => Some(text.clone()),
            Value::Array(parts) => parts.iter().find_map(|part| {
                (part.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| part.get("text").and_then(Value::as_str).map(str::to_string))
                    .flatten()
            }),
            _ => None,
        },
        _ => None,
    }
}

/// The trimmed start of `text`, at most [`MARKER_CHARS`] characters, cut
/// before the first line break (so whitespace normalization of later lines
/// cannot matter).
fn excerpt(text: &str) -> String {
    let first_line = text.trim().lines().next().unwrap_or_default().trim();
    first_line.chars().take(MARKER_CHARS).collect()
}

/// Every string anywhere inside `value`.
fn strings_in<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings_in(item, out)),
        Value::Object(map) => map.values().for_each(|item| strings_in(item, out)),
        _ => {}
    }
}

fn messages_contain(messages: &[Value], needle: &str) -> bool {
    let mut strings = Vec::new();
    for message in messages {
        strings_in(message, &mut strings);
    }
    strings.iter().any(|text| text.contains(needle))
}

/// Does a string in `messages` start with `marker` (after leading
/// whitespace)? Strings carrying the probe's nonce are not history and never
/// count, and a marker must start a string (a message's text, a text block or
/// a tool result), so a short first message such as "hi" is not found inside
/// unrelated text Claude Code adds (system reminders, the probe).
fn messages_carry(messages: &[Value], marker: &str, probe_nonce: &str) -> bool {
    let mut strings = Vec::new();
    for message in messages {
        strings_in(message, &mut strings);
    }
    strings
        .iter()
        .any(|text| !text.contains(probe_nonce) && text.trim_start().starts_with(marker))
}

/// What the resumed `claude` showed it loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoadedHistory {
    /// Messages API requests that reached the endpoint.
    pub requests: usize,
    /// Messages before the one carrying the probe, in the request that
    /// carried it (the history `claude` resumed with), when one did.
    pub history_messages: Option<usize>,
}

/// Judge the requests `claude` sent: one of them must carry both markers,
/// each starting a string of its messages other than the probe
/// ([`messages_carry`]). Returns what was loaded, or the markers no request
/// carried.
pub fn evaluate_requests(
    requests: &[Value],
    markers: &SessionMarkers,
    probe_nonce: &str,
) -> Result<LoadedHistory, Vec<String>> {
    let message_lists: Vec<&[Value]> = requests
        .iter()
        .filter_map(|request| request.get("messages").and_then(Value::as_array))
        .map(Vec::as_slice)
        .collect();
    // The probe is the new user turn; Claude Code may put other blocks in
    // the same message and add messages after it (2.1.272 appends a
    // `system`-role message), so it is found by content, not position.
    let history_messages = message_lists.iter().find_map(|messages| {
        messages
            .iter()
            .position(|message| messages_contain(std::slice::from_ref(message), probe_nonce))
    });
    let complete = message_lists.iter().any(|messages| {
        messages_carry(messages, &markers.first_message, probe_nonce)
            && messages_carry(messages, &markers.last_message, probe_nonce)
    });
    if complete {
        return Ok(LoadedHistory {
            requests: requests.len(),
            history_messages,
        });
    }
    let mut missing = Vec::new();
    if !message_lists
        .iter()
        .any(|messages| messages_carry(messages, &markers.first_message, probe_nonce))
    {
        missing.push(format!("the first message ({:?})", markers.first_message));
    }
    if !message_lists
        .iter()
        .any(|messages| messages_carry(messages, &markers.last_message, probe_nonce))
    {
        missing.push(format!("the last message ({:?})", markers.last_message));
    }
    if missing.is_empty() {
        missing.push("the first and the last message in the same request".to_string());
    }
    Err(missing)
}

/// The result of a successful verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeVerifyReport {
    /// Always `true` in a report: a failed verification is an error.
    pub verified: bool,
    /// The `claude` that resumed the session (the first on `PATH`, the one
    /// the printed resume command runs).
    pub claude_binary: PathBuf,
    /// Its version, when `claude --version` answered.
    pub claude_version: Option<String>,
    /// The command line it ran (in the session's working directory, with a
    /// temporary `CLAUDE_CONFIG_DIR`).
    pub command: Vec<String>,
    /// The first and last message it was required to load.
    pub markers: SessionMarkers,
    /// What it showed it loaded.
    pub loaded: LoadedHistory,
    /// How the check works, in one sentence, for the report.
    pub method: String,
}

/// The session to verify: its exact bytes, ID and working directory.
#[derive(Debug, Clone, Copy)]
pub struct ClaudeVerifyRequest<'a> {
    pub session_bytes: &'a [u8],
    pub session_id: &'a str,
    pub cwd: &'a Path,
}

#[derive(Clone, Default)]
struct Captured {
    requests: Arc<Mutex<Vec<Value>>>,
}

/// The loopback endpoint: records each Messages API request and answers it
/// with [`VERIFY_REPLY`], streamed or not, as the request asks.
struct VerifyEndpoint {
    url: String,
    captured: Captured,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl VerifyEndpoint {
    async fn start() -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let captured = Captured::default();
        let router = Router::new()
            .route("/v1/messages", post(answer_messages))
            .route("/v1/messages/count_tokens", post(answer_count_tokens))
            .fallback(|| async { StatusCode::NOT_FOUND })
            // A transcript can be tens of megabytes.
            .layer(DefaultBodyLimit::disable())
            .with_state(captured.clone());
        let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Self {
            url,
            captured,
            shutdown: Some(shutdown),
            task,
        })
    }

    fn requests(&self) -> Vec<Value> {
        self.captured
            .requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }

    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), &mut self.task).await;
        self.task.abort();
    }
}

async fn answer_messages(State(captured): State<Captured>, body: Bytes) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("unreadable request: {err}"),
            )
                .into_response();
        }
    };
    let stream = request.get("stream").and_then(Value::as_bool) == Some(true);
    let model = request.get("model").and_then(Value::as_str).unwrap_or("verify").to_string();
    if let Ok(mut requests) = captured.requests.lock() {
        requests.push(request);
    }
    let message = |content: Value, stop_reason: Value| {
        json!({
            "id": "msg_ah_session_verify",
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": content,
            "stop_reason": stop_reason,
            "stop_sequence": null,
            "usage": {"input_tokens": 1, "output_tokens": 1},
        })
    };
    if !stream {
        return axum::Json(message(
            json!([{"type": "text", "text": VERIFY_REPLY}]),
            json!("end_turn"),
        ))
        .into_response();
    }
    let events = [
        (
            "message_start",
            json!({"type": "message_start", "message": message(json!([]), Value::Null)}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": VERIFY_REPLY}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 1}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    let body: String = events
        .iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect();
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn answer_count_tokens() -> Response {
    axum::Json(json!({"input_tokens": 1})).into_response()
}

/// A proxy that lets nothing through: every proxy variable of the resumed
/// `claude` points here, so a request it sends anywhere but the loopback
/// endpoint (exempted by `NO_PROXY`) arrives here instead. Only the request
/// line is read (for an HTTPS target that is `CONNECT host:port`, before
/// any encrypted byte); it is answered with HTTP 403 and the connection is
/// closed, and the target host is recorded.
struct BlockingProxy {
    url: String,
    targets: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl BlockingProxy {
    async fn start() -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let targets = Arc::new(Mutex::new(Vec::new()));
        let recorded = targets.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let target = refuse_proxied(stream).await;
                    if let Ok(mut targets) = recorded.lock() {
                        if !targets.contains(&target) {
                            targets.push(target);
                        }
                    }
                });
            }
        });
        Ok(Self { url, targets, task })
    }

    fn targets(&self) -> Vec<String> {
        self.targets.lock().map(|targets| targets.clone()).unwrap_or_default()
    }

    fn stop(self) {
        self.task.abort();
    }
}

/// Read the request line of one proxied connection, refuse it, and return
/// the host it was for.
async fn refuse_proxied(mut stream: tokio::net::TcpStream) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut head = Vec::new();
    let mut buf = [0u8; 512];
    let read = tokio::time::timeout(Duration::from_secs(5), async {
        while !head.contains(&b'\n') && head.len() < 8192 {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
    })
    .await;
    let _ = read;
    let body = "blocked by ah session migrate --verify\n";
    let _ = stream
        .write_all(
            format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
    let _ = stream.shutdown().await;
    proxied_host(&String::from_utf8_lossy(&head))
}

/// The host a proxy request line names: `CONNECT host:port HTTP/1.1` or
/// `POST http://host[:port]/path HTTP/1.1`. Only the host is kept.
fn proxied_host(head: &str) -> String {
    let line = head.lines().next().unwrap_or_default();
    let target = line.split_whitespace().nth(1).unwrap_or("an unknown host");
    let without_scheme = target.split_once("://").map_or(target, |(_, rest)| rest);
    without_scheme
        .split(['/', '?'])
        .next()
        .filter(|host| !host.is_empty())
        .unwrap_or("an unknown host")
        .to_string()
}

/// `env` keys in managed settings that can route `claude`'s model requests
/// (endpoint, provider, credentials, proxies): all `ANTHROPIC_*`,
/// `CLAUDE_CODE_USE_*`, cloud-provider and proxy variables.
fn is_routing_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "ANTHROPIC_",
        "CLAUDE_CODE_USE_",
        "AWS_",
        "VERTEX_",
        "CLOUD_ML_",
        "GOOGLE_",
        "AZURE_",
    ]
    .iter()
    .any(|prefix| upper.starts_with(prefix))
        || matches!(
            upper.as_str(),
            "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"
        )
}

/// Why the managed settings document `text` (JSON) could route `claude`
/// elsewhere, if it could: routing keys in its `env`, or a document that is
/// not a JSON object (unknown content is treated as routing, failing safe).
pub fn managed_settings_routing(text: &str) -> Option<String> {
    ah_recorder::claude_code_settings::document_env_keys(text, &is_routing_env_key)
}

/// The managed settings documents under `dirs` and, on macOS, the MDM
/// preferences under `managed_preferences`: the first that could route
/// `claude` elsewhere, with why.
///
/// The enumeration and the fail-closed reading rules are
/// [`ah_recorder::claude_code_settings`]'s, shared with the shell-pinning
/// question `ah_recorder::agent_shell` asks of the same documents. Only the
/// key test below is this module's. Keeping a second copy of the list is how
/// a source goes missing from one of them.
pub fn find_routing_managed_settings(
    dirs: &[PathBuf],
    managed_preferences: Option<&Path>,
) -> Option<(PathBuf, String)> {
    let sources = ah_recorder::claude_code_settings::managed_sources(dirs, managed_preferences);
    ah_recorder::claude_code_settings::find_env_key(&sources, &is_routing_env_key)
        .map(|found| (found.source, found.reason))
}

/// [`find_routing_managed_settings`] on this machine's locations, plus the
/// one administrator source whose path comes from the environment rather
/// than from a fixed location: the cache of the settings the server
/// delivered.
///
/// That cache is merged into `policySettings` at a **higher** tier than
/// either of the two above (`C5` puts it at tier 0), and a routing key in
/// its `env` reaches `claude` exactly as one in `managed-settings.json`
/// does — a *verified* payload skips the `si` narrowing entirely, so
/// `ANTHROPIC_BASE_URL` and the rest survive it. Leaving it out here would
/// be the thin second copy of the enumeration
/// `ah_recorder::claude_code_settings` exists to prevent.
fn routing_managed_settings_on_this_machine() -> Option<(PathBuf, String)> {
    let dirs: Vec<PathBuf> = MANAGED_SETTINGS_DIRS.iter().map(PathBuf::from).collect();
    #[cfg(target_os = "macos")]
    let preferences = Some(Path::new("/Library/Managed Preferences"));
    #[cfg(not(target_os = "macos"))]
    let preferences: Option<&Path> = None;
    let from_env = |name: &str| std::env::var_os(name);
    // An anchor for a `CLAUDE_CONFIG_DIR` that resolves to a relative path
    // (`ah_recorder::claude_code_settings::config_dir`). It is deliberately
    // *this* process's cwd and not the verification run's: that run sets
    // `current_dir(request.cwd)` and an absolute `CLAUDE_CONFIG_DIR` of its
    // own, so no relative `be()` of the ambient environment can reach the
    // `claude` it launches, and `request.cwd` is not in scope here anyway.
    // What the anchor buys is that an ambient empty or relative
    // `CLAUDE_CONFIG_DIR` still names a directory this check can read,
    // rather than an `Unresolvable` that would refuse every verification on
    // the host. Reading a cache the child will not read is the same
    // fail-closed over-read the rest of the enumeration already makes.
    let cwd = std::env::current_dir().ok();
    let remote =
        ah_recorder::claude_code_settings::remote_managed_sources(&from_env, cwd.as_deref());
    ah_recorder::claude_code_settings::find_env_key(&remote, &is_routing_env_key)
        .map(|found| (found.source, found.reason))
        .or_else(|| find_routing_managed_settings(&dirs, preferences))
}

/// Why `claude` cannot be verified safely on this machine, if it cannot:
/// administrator-managed settings that could route it away from ah's
/// loopback endpoint. Tests that run the real `claude` against a mock skip
/// on this too.
pub fn managed_settings_obstacle() -> Option<String> {
    routing_managed_settings_on_this_machine().map(|(path, reason)| {
        format!(
            "managed Claude Code settings in {} {reason}",
            path.display()
        )
    })
}

/// Hardening flags the installed `claude` supports, from its `--help`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudeHardeningFlags {
    pub bare: bool,
    pub strict_mcp_config: bool,
    pub setting_sources: bool,
    pub settings: bool,
}

impl ClaudeHardeningFlags {
    /// The flags `help` (the text of `claude --help`) lists.
    pub fn from_help(help: &str) -> Self {
        let lists = |flag: &str| {
            help.split(|c: char| c.is_whitespace() || c == ',')
                .any(|word| word == flag || word.starts_with(&format!("{flag}=")))
        };
        Self {
            bare: lists("--bare"),
            strict_mcp_config: lists("--strict-mcp-config"),
            setting_sources: lists("--setting-sources"),
            settings: lists("--settings"),
        }
    }
}

/// The arguments of the verification run, after the binary.
pub fn verify_args(
    flags: ClaudeHardeningFlags,
    endpoint_url: &str,
    proxy_url: &str,
    session_id: &str,
    probe: &str,
) -> Vec<String> {
    let mut args = vec!["-p".to_string()];
    if flags.bare {
        args.push("--bare".into());
    }
    if flags.strict_mcp_config {
        args.push("--strict-mcp-config".into());
    }
    if flags.setting_sources {
        args.push("--setting-sources".into());
        args.push(String::new());
    }
    if flags.settings {
        args.push("--settings".into());
        args.push(json!({"env": child_env(endpoint_url, proxy_url)}).to_string());
    }
    args.extend([
        "--resume".to_string(),
        session_id.to_string(),
        "--fork-session".to_string(),
        "--no-session-persistence".to_string(),
        probe.to_string(),
    ]);
    args
}

/// Attempts at the hardening probe before its failure is the answer.
///
/// CAREFUL: a probe that could not be run says nothing about the installed
/// binary, and must not be read as "it does not support the flags" -- that
/// refusal names the wrong cause and sends the operator after their Claude
/// Code version. It took one loaded runner to show it: run 44226093686, job
/// 134541997841 on m3-agent-harbor-001, 21194 tests on 16 cores, where a
/// stand-in `/bin/sh` that answers `--help` in a millisecond did not answer
/// within the probe's budget, and the verification refused with "the
/// installed `.../truncated/claude` lists neither --settings nor
/// --setting-sources in its --help". One retry covers that; a second
/// failure is reported as what it is, by [`ClaudeVerifyError::HelpProbe`].
const HELP_PROBE_ATTEMPTS: u32 = 2;

async fn hardening_flags(
    binary: &Path,
    budget: Duration,
) -> Result<ClaudeHardeningFlags, BoundedOutputError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut command = crate::binary_resolver::agent_command(&binary.to_string_lossy());
        command.arg("--help").env_clear().envs(passed_env());
        // Bounded; a timed-out probe is killed with its process group.
        match crate::installed_version::bounded_probe_output(command, budget).await {
            Ok(output) => {
                return Ok(ClaudeHardeningFlags::from_help(&format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )));
            }
            Err(error) if attempt >= HELP_PROBE_ATTEMPTS => return Err(error),
            Err(_) => {}
        }
    }
}

/// The variables that route the resumed `claude`: the loopback endpoint, the
/// dummy key, the blocking proxy for everything else. Set in its process
/// environment and again through `--settings`, which project settings cannot
/// override.
fn child_env(endpoint_url: &str, proxy_url: &str) -> serde_json::Map<String, Value> {
    let mut env = serde_json::Map::new();
    env.insert("ANTHROPIC_BASE_URL".into(), endpoint_url.into());
    env.insert("ANTHROPIC_API_KEY".into(), DUMMY_API_KEY.into());
    for name in PROXY_ENV {
        env.insert((*name).into(), proxy_url.into());
    }
    env.insert("NO_PROXY".into(), NO_PROXY_HOSTS.into());
    env.insert("no_proxy".into(), NO_PROXY_HOSTS.into());
    env
}

fn passed_env() -> Vec<(String, std::ffi::OsString)> {
    PASSED_ENV
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name.to_string(), value)))
        .collect()
}

/// Verify that the first `claude` on `PATH` resumes `request` with its whole
/// history (see the module docs for how).
pub async fn verify_claude_resume(
    request: ClaudeVerifyRequest<'_>,
) -> Result<ClaudeVerifyReport, ClaudeVerifyError> {
    let binary = claude_on_path().map_err(|_| ClaudeVerifyError::NotFound)?;
    verify_claude_resume_with(&binary, request, CLAUDE_VERIFY_TIMEOUT).await
}

/// [`verify_claude_resume`] with the binary and timeout explicit.
pub async fn verify_claude_resume_with(
    binary: &Path,
    request: ClaudeVerifyRequest<'_>,
    timeout: Duration,
) -> Result<ClaudeVerifyReport, ClaudeVerifyError> {
    verify_claude_resume_checked(
        binary,
        request,
        timeout,
        HELP_PROBE_TIMEOUT.min(timeout),
        routing_managed_settings_on_this_machine(),
    )
    .await
}

/// [`verify_claude_resume_with`] with the managed-settings finding and the
/// probe's own budget explicit.
///
/// The two budgets are separate because they measure different things. A
/// caller that wants the resume killed after two seconds is not saying that
/// `claude --help` must answer within two seconds, and a test that picks a
/// short `timeout` to exercise the resume timeout should not thereby squeeze
/// the probe: the stand-in answers `--help` in a millisecond, and it has
/// twice missed a 2 s budget twice in a row on a loaded runner -- run
/// 44226093686 (which is why [`HELP_PROBE_ATTEMPTS`] exists) and the
/// aarch64-darwin shard of run 45300517689, where the refusal reached the
/// assertion instead of the `TimedOut` the test is about. The public entry
/// points still pass `HELP_PROBE_TIMEOUT.min(timeout)`, because a caller with
/// a 300 ms budget means it.
async fn verify_claude_resume_checked(
    binary: &Path,
    request: ClaudeVerifyRequest<'_>,
    timeout: Duration,
    probe_budget: Duration,
    managed_settings: Option<(PathBuf, String)>,
) -> Result<ClaudeVerifyReport, ClaudeVerifyError> {
    let markers = session_markers(request.session_bytes).ok_or(ClaudeVerifyError::NoMessages)?;
    if !request.cwd.is_dir() {
        return Err(ClaudeVerifyError::MissingCwd(request.cwd.to_path_buf()));
    }
    if let Some((source_path, reason)) = managed_settings {
        return Err(ClaudeVerifyError::ManagedSettings {
            source_path,
            reason,
        });
    }
    let flags = hardening_flags(binary, probe_budget).await.map_err(|error| {
        ClaudeVerifyError::HelpProbe {
            binary: binary.to_path_buf(),
            reason: error.to_string(),
        }
    })?;
    if !flags.settings && !flags.setting_sources {
        return Err(ClaudeVerifyError::Unsupported {
            binary: binary.to_path_buf(),
        });
    }
    let setup = |what: &str, err: &dyn std::fmt::Display| {
        ClaudeVerifyError::Setup(format!("{what}: {err}"))
    };
    let scratch = tempfile::Builder::new()
        .prefix("ah-session-verify-")
        .tempdir()
        .map_err(|err| setup("creating a temporary directory", &err))?;
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home).map_err(|err| setup("creating a temporary HOME", &err))?;
    let store = ClaudeSessionStore::new(scratch.path().join("claude-config"));
    store
        .install(request.cwd, request.session_id, request.session_bytes)
        .map_err(|err| setup("installing the session into a temporary store", &err))?;

    let claude_version = installed_version::claude_version_of(
        binary,
        installed_version::CLAUDE_VERSION_PROBE_TIMEOUT,
    )
    .await
    .ok();
    let endpoint = VerifyEndpoint::start()
        .await
        .map_err(|err| setup("starting the loopback endpoint", &err))?;
    let proxy = BlockingProxy::start()
        .await
        .map_err(|err| setup("starting the blocking proxy", &err))?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let probe = format!(
        "This is `ah session migrate --verify` checking that this migrated session loads \
         (verification {nonce}). Reply with {VERIFY_REPLY}."
    );
    let args = verify_args(flags, &endpoint.url, &proxy.url, request.session_id, &probe);

    let mut command = crate::binary_resolver::agent_command(&binary.to_string_lossy());
    command
        .args(&args)
        .current_dir(request.cwd)
        .env_clear()
        .envs(passed_env())
        .envs(
            child_env(&endpoint.url, &proxy.url)
                .into_iter()
                .filter_map(|(name, value)| value.as_str().map(|value| (name, value.to_string()))),
        )
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CLAUDE_CONFIG_DIR", &store.config_dir)
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let run = tokio::time::timeout(timeout, command.output()).await;
    let requests = endpoint.requests();
    endpoint.stop().await;
    let blocked = proxy.targets();
    proxy.stop();
    let output = match run {
        Ok(Ok(output)) => output,
        Ok(Err(source)) => {
            return Err(ClaudeVerifyError::Spawn {
                binary: binary.to_path_buf(),
                source,
            });
        }
        Err(_) if !blocked.is_empty() => {
            return Err(ClaudeVerifyError::Blocked {
                targets: blocked,
                output: String::new(),
            });
        }
        Err(_) => {
            return Err(ClaudeVerifyError::TimedOut {
                binary: binary.to_path_buf(),
                timeout,
            });
        }
    };
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if combined.contains("No conversation found") {
        return Err(ClaudeVerifyError::NotFoundByClaude { output: combined });
    }
    if !blocked.is_empty() {
        return Err(ClaudeVerifyError::Blocked {
            targets: blocked,
            output: combined,
        });
    }
    if !output.status.success() {
        return Err(ClaudeVerifyError::Failed {
            status: output.status.to_string(),
            output: combined,
        });
    }
    let message_requests: Vec<Value> = requests
        .into_iter()
        .filter(|request| request.get("messages").is_some())
        .collect();
    if message_requests.is_empty() {
        return Err(ClaudeVerifyError::NoRequest { output: combined });
    }
    let loaded = evaluate_requests(&message_requests, &markers, &nonce).map_err(|missing| {
        ClaudeVerifyError::HistoryNotLoaded {
            requests: message_requests.len(),
            missing,
        }
    })?;
    let mut command_line = vec![binary.display().to_string()];
    command_line.extend(args.iter().map(|arg| {
        if arg.contains("ANTHROPIC_BASE_URL") {
            "<settings: loopback endpoint, blocking proxy>".to_string()
        } else {
            arg.clone()
        }
    }));
    Ok(ClaudeVerifyReport {
        verified: true,
        claude_binary: binary.to_path_buf(),
        claude_version,
        command: command_line,
        markers,
        loaded,
        method: "claude resumed a temporary copy of the session bytes, with its model endpoint \
                 pointed at a loopback endpoint in ah that answers every request with a fixed \
                 reply and every other destination refused by a blocking proxy; the request it \
                 built carried the first and the last message, and nothing was sent to a model"
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str, content: Value) -> String {
        json!({"type": kind, "isSidechain": false, "message": {"role": kind, "content": content}})
            .to_string()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn markers_are_the_first_and_last_messages_with_text() {
        let lines = [
            json!({"type": "summary", "summary": "title"}).to_string(),
            entry("user", json!("  FIRST user prompt\nsecond line")),
            entry("assistant", json!([{"type": "tool_use", "id": "toolu_1", "name": "run_command", "input": {}}])),
            entry("user", json!([{"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "tool OUTPUT"}]}])),
            json!({"type": "user", "isSidechain": true, "message": {"role": "user", "content": "side"}}).to_string(),
            json!({"type": "user", "isMeta": true, "message": {"role": "user", "content": "meta"}}).to_string(),
            "{not json".to_string(),
            entry("assistant", json!([{"type": "thinking", "thinking": "hmm"}])),
        ];
        let markers = session_markers(lines.join("\n").as_bytes()).expect("markers");
        assert_eq!(markers.first_message, "FIRST user prompt");
        assert_eq!(markers.last_message, "tool OUTPUT");
        assert_eq!(markers.message_count, 4);

        let long = "x".repeat(200);
        let markers = session_markers(entry("user", json!(long)).as_bytes()).unwrap();
        assert_eq!(markers.first_message.chars().count(), MARKER_CHARS);
        assert_eq!(markers.first_message, markers.last_message);

        assert_eq!(session_markers(b""), None);
        assert_eq!(
            session_markers(
                entry(
                    "assistant",
                    json!([{"type": "tool_use", "id": "t", "name": "x", "input": {}}])
                )
                .as_bytes()
            ),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn requests_must_carry_both_markers_in_one_request() {
        let markers = SessionMarkers {
            first_message: "FIRST".into(),
            last_message: "LAST".into(),
            message_count: 3,
        };
        let request = |messages: Value| json!({"model": "m", "messages": messages});
        let full = request(json!([
            {"role": "user", "content": [{"type": "text", "text": "<system-reminder>x</system-reminder>"}, {"type": "text", "text": "  FIRST prompt"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "LAST answer"}]},
            {"role": "user", "content": [{"type": "text", "text": "probe nonce-1"}]},
        ]));
        assert_eq!(
            evaluate_requests(std::slice::from_ref(&full), &markers, "nonce-1"),
            Ok(LoadedHistory {
                requests: 1,
                history_messages: Some(2)
            })
        );
        // A side request without the probe does not hide the full one.
        let side = request(json!([{"role": "user", "content": "title please"}]));
        assert_eq!(
            evaluate_requests(&[side.clone(), full], &markers, "nonce-1"),
            Ok(LoadedHistory {
                requests: 2,
                history_messages: Some(2)
            })
        );
        // Messages after the probe (a trailing system message) do not hide it.
        let trailing = request(json!([
            {"role": "user", "content": "FIRST prompt"},
            {"role": "assistant", "content": "LAST answer"},
            {"role": "user", "content": [{"type": "text", "text": "<system-reminder>"}, {"type": "text", "text": "probe nonce-1"}]},
            {"role": "system", "content": [{"type": "text", "text": "# Environment"}]},
        ]));
        assert_eq!(
            evaluate_requests(&[trailing], &markers, "nonce-1"),
            Ok(LoadedHistory {
                requests: 1,
                history_messages: Some(2)
            })
        );

        let truncated = request(json!([
            {"role": "assistant", "content": [{"type": "text", "text": "LAST answer"}]},
            {"role": "user", "content": "probe nonce-1"},
        ]));
        let missing = evaluate_requests(&[truncated], &markers, "nonce-1").unwrap_err();
        assert_eq!(missing.len(), 1);
        assert!(missing[0].contains("first message") && missing[0].contains("FIRST"));

        // No false positive: a marker inside the probe, or merely inside
        // other text (a system reminder mentioning it), is not history.
        let echoed = request(json!([
            {"role": "user", "content": [{"type": "text", "text": "<system-reminder>see FIRST</system-reminder>"}]},
            {"role": "assistant", "content": "LAST answer"},
            {"role": "user", "content": "FIRST probe nonce-1"},
        ]));
        let missing = evaluate_requests(&[echoed], &markers, "nonce-1").unwrap_err();
        assert_eq!(missing.len(), 1, "{missing:?}");
        assert!(missing[0].contains("first message"), "{missing:?}");

        let split = [
            request(json!([{"role": "user", "content": "FIRST"}])),
            request(json!([{"role": "user", "content": "LAST"}])),
        ];
        let missing = evaluate_requests(&split, &markers, "nonce-1").unwrap_err();
        assert!(missing[0].contains("same request"), "{missing:?}");

        let missing = evaluate_requests(&[side], &markers, "nonce-1").unwrap_err();
        assert_eq!(missing.len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn hardening_flags_come_from_help_and_shape_the_command() {
        let help = "  --bare      Minimal mode\n  --strict-mcp-config  Only\n  --setting-sources <sources>  x\n  --settings <file-or-json>\n";
        let flags = ClaudeHardeningFlags::from_help(help);
        assert_eq!(
            flags,
            ClaudeHardeningFlags {
                bare: true,
                strict_mcp_config: true,
                setting_sources: true,
                settings: true
            }
        );
        // `--settings` is not mistaken for `--setting-sources` or vice versa.
        let only_sources = ClaudeHardeningFlags::from_help("--setting-sources <s>");
        assert!(only_sources.setting_sources && !only_sources.settings && !only_sources.bare);

        let args = verify_args(
            flags,
            "http://127.0.0.1:1",
            "http://127.0.0.1:2",
            "id-1",
            "probe",
        );
        assert_eq!(&args[..2], ["-p", "--bare"]);
        let tail: Vec<&str> = args.iter().rev().take(5).rev().map(String::as_str).collect();
        assert_eq!(
            tail,
            [
                "--resume",
                "id-1",
                "--fork-session",
                "--no-session-persistence",
                "probe"
            ]
        );
        let settings = args.iter().position(|arg| arg == "--settings").unwrap();
        let value: Value = serde_json::from_str(&args[settings + 1]).unwrap();
        assert_eq!(value["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:1");
        assert_eq!(value["env"]["ANTHROPIC_API_KEY"], DUMMY_API_KEY);
        for name in PROXY_ENV {
            assert_eq!(value["env"][name], "http://127.0.0.1:2", "{name}");
        }
        assert_eq!(value["env"]["NO_PROXY"], NO_PROXY_HOSTS);
        let sources = args.iter().position(|arg| arg == "--setting-sources").unwrap();
        assert_eq!(args[sources + 1], "");

        let plain = verify_args(ClaudeHardeningFlags::default(), "u", "p", "id-1", "probe");
        assert_eq!(
            plain,
            [
                "-p",
                "--resume",
                "id-1",
                "--fork-session",
                "--no-session-persistence",
                "probe"
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn endpoint_records_requests_and_answers_streamed_and_plain() {
        let endpoint = VerifyEndpoint::start().await.unwrap();
        let url = endpoint.url.clone();
        let big = "y".repeat(3 * 1024 * 1024);
        let (streamed, plain, count, unknown) = tokio::task::spawn_blocking(move || {
            // (status, content type, body); an HTTP error status is returned
            // as such, any other failure panics.
            let post = |path: &str, body: Value| -> (u16, String, String) {
                match ureq::post(&format!("{url}{path}")).send_string(&body.to_string()) {
                    Ok(resp) => {
                        let content_type = resp.header("content-type").unwrap_or("").to_string();
                        (resp.status(), content_type, resp.into_string().unwrap())
                    }
                    Err(ureq::Error::Status(code, _)) => (code, String::new(), String::new()),
                    Err(other) => panic!("{other}"),
                }
            };
            let streamed_request = json!({
                "model": "m1",
                "stream": true,
                "messages": [{"role": "user", "content": big}],
            });
            let plain_request =
                json!({"model": "m2", "messages": [{"role": "user", "content": "hi"}]});
            (
                post("/v1/messages?beta=true", streamed_request),
                post("/v1/messages", plain_request),
                post("/v1/messages/count_tokens", json!({"messages": []})),
                post("/v1/other", json!({})).0,
            )
        })
        .await
        .unwrap();
        assert_eq!(streamed.0, 200);
        assert!(streamed.1.starts_with("text/event-stream"));
        assert!(streamed.2.contains("event: message_stop") && streamed.2.contains("\"m1\""));
        assert!(streamed.2.contains(&format!("\"text\":\"{VERIFY_REPLY}\"")));
        let plain_body: Value = serde_json::from_str(&plain.2).unwrap();
        assert_eq!(plain_body["content"][0]["text"], VERIFY_REPLY);
        assert_eq!(plain_body["model"], "m2");
        assert_eq!(count.0, 200);
        assert_eq!(unknown, 404);
        let requests = endpoint.requests();
        assert_eq!(
            requests.len(),
            2,
            "count_tokens and unknown paths are not recorded"
        );
        assert_eq!(
            requests[0]["messages"][0]["content"].as_str().unwrap().len(),
            3 * 1024 * 1024
        );
        endpoint.stop().await;
    }

    /// The hardening part of the real `claude --help`. Only the Unix stand-in
    /// below uses it.
    #[cfg(unix)]
    const STAND_IN_HELP: &str =
        "  --bare  Minimal mode\n  --setting-sources <sources>  x\n  --settings <file-or-json>  y";

    /// What the probe gets in these tests: the production ceiling, not the
    /// verification timeout a case happens to pick. A test about the resume
    /// timeout must not also be a test of how fast this host can run
    /// `/bin/sh` -- see [`verify_claude_resume_checked`].
    #[cfg(unix)]
    const PROBE: Duration = HELP_PROBE_TIMEOUT;

    /// A stand-in `claude`: answers `--version` and `--help` like the real
    /// one, and runs `body` for the verification run.
    #[cfg(unix)]
    fn stand_in(dir: &Path, name: &str, body: &str) -> PathBuf {
        stand_in_with_help(dir, name, STAND_IN_HELP, body)
    }

    #[cfg(unix)]
    fn stand_in_with_help(dir: &Path, name: &str, help: &str, body: &str) -> PathBuf {
        let bin = dir.join(name);
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("claude");
        ah_test_process_tree::write_executable(
            &path,
            format!(
                "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.300 (Claude Code)'; exit 0;; --help) printf '%s\\n' '{help}'; exit 0;; esac\n{body}\n"
            ),
        )
        .unwrap();
        path
    }

    /// Stand-in `claude` scripts: the outcomes `claude` itself can produce
    /// (not found, failure, success without a request, a request with or
    /// without the whole history) are told apart, and the run sees only the
    /// scrubbed environment, in the session's working directory.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn claude_outcomes_are_told_apart_and_the_environment_is_scrubbed() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let bytes = [
            entry("user", json!("FIRST prompt")),
            entry("assistant", json!([{"type": "text", "text": "LAST reply"}])),
        ]
        .join("\n");
        let request = ClaudeVerifyRequest {
            session_bytes: bytes.as_bytes(),
            session_id: "11111111-2222-4333-8444-555555555555",
            cwd: &cwd,
        };
        let timeout = Duration::from_secs(30);

        let not_found = stand_in(
            dir.path(),
            "not-found",
            "echo 'No conversation found with session ID: x' >&2; exit 1",
        );
        let err = verify_claude_resume_checked(&not_found, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClaudeVerifyError::NotFoundByClaude { .. }),
            "{err}"
        );

        let failing = stand_in(dir.path(), "failing", "echo boom >&2; exit 3");
        let err = verify_claude_resume_checked(&failing, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClaudeVerifyError::Failed { .. }) && err.to_string().contains("boom"),
            "{err}"
        );

        // Exits 0 without asking the endpoint, and records its environment.
        let env_file = dir.path().join("env.txt");
        let silent = stand_in(
            dir.path(),
            "silent",
            &format!("env > '{0}'; pwd >> '{0}'; echo OK", env_file.display()),
        );
        std::env::set_var("ANTHROPIC_AUTH_TOKEN", "must-not-leak");
        let err = verify_claude_resume_checked(&silent, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        std::env::remove_var("ANTHROPIC_AUTH_TOKEN");
        assert!(matches!(err, ClaudeVerifyError::NoRequest { .. }), "{err}");
        let env = std::fs::read_to_string(&env_file).unwrap();
        assert!(!env.contains("must-not-leak"), "{env}");
        assert!(
            env.contains("ANTHROPIC_BASE_URL=http://127.0.0.1:"),
            "{env}"
        );
        assert!(
            env.contains(&format!("ANTHROPIC_API_KEY={DUMMY_API_KEY}")),
            "{env}"
        );
        assert!(env.contains("CLAUDE_CONFIG_DIR=") && env.contains("ah-session-verify-"));
        assert!(env.contains("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"));
        for name in PROXY_ENV {
            assert!(
                env.contains(&format!("{name}=http://127.0.0.1:")),
                "{name} points at the blocking proxy: {env}"
            );
        }
        assert!(env.contains(&format!("NO_PROXY={NO_PROXY_HOSTS}")), "{env}");
        assert!(
            env.lines()
                .any(|line| line.starts_with("HOME=") && line.contains("ah-session-verify-")),
            "a temporary HOME: {env}"
        );
        assert!(
            env.trim_end().ends_with("/work"),
            "runs in the session cwd: {env}"
        );

        // Posts `prefix` (raw JSON messages) followed by the probe's nonce,
        // as the real claude posts the resumed history followed by the probe.
        let posting = |name: &str, prefix: &str| {
            let prefix_file = dir.path().join(format!("{name}.json"));
            std::fs::write(&prefix_file, prefix).unwrap();
            let body_file = dir.path().join(format!("{name}-body.json"));
            stand_in(
                dir.path(),
                name,
                &format!(
                    "for last; do :; done\n\
                     nonce=$(printf '%s' \"$last\" | sed 's/.*verification \\([0-9a-f-]*\\).*/\\1/')\n\
                     printf '{{\"model\":\"m\",\"messages\":[%s{{\"role\":\"user\",\"content\":\"%s\"}}]}}' \"$(cat '{prefix}')\" \"$nonce\" > '{body}'\n\
                     curl -s -o /dev/null -H 'content-type: application/json' --data-binary @'{body}' \"$ANTHROPIC_BASE_URL/v1/messages\" || exit 9\n\
                     echo OK",
                    prefix = prefix_file.display(),
                    body = body_file.display(),
                ),
            )
        };
        let good = posting(
            "good",
            r#"{"role":"user","content":"FIRST prompt"},{"role":"assistant","content":[{"type":"text","text":"LAST reply"}]},"#,
        );
        let report = verify_claude_resume_checked(&good, request, timeout, PROBE, None)
            .await
            .unwrap();
        assert!(report.verified);
        assert_eq!(
            report.loaded,
            LoadedHistory {
                requests: 1,
                history_messages: Some(2)
            }
        );
        assert_eq!(report.markers.first_message, "FIRST prompt");
        assert_eq!(report.claude_version.as_deref(), Some("2.1.300"));
        assert!(report.command.iter().any(|arg| arg == "--fork-session"));

        let truncated = posting(
            "truncated",
            r#"{"role":"assistant","content":[{"type":"text","text":"LAST reply"}]},"#,
        );
        let err = verify_claude_resume_checked(&truncated, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClaudeVerifyError::HistoryNotLoaded { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("first message"), "{err}");

        let gone = dir.path().join("gone");
        let missing_cwd = ClaudeVerifyRequest {
            cwd: &gone,
            ..request
        };
        assert!(matches!(
            verify_claude_resume_checked(&good, missing_cwd, timeout, PROBE, None)
                .await
                .unwrap_err(),
            ClaudeVerifyError::MissingCwd(_)
        ));

        // A request for anywhere but the loopback endpoint goes to the
        // blocking proxy, is refused there, and fails the verification even
        // though the stand-in exits 0. (203.0.113.1 is TEST-NET-3: nothing
        // could answer it anyway.)
        let escaping = stand_in(
            dir.path(),
            "escaping",
            "curl -s -o /dev/null -H 'content-type: application/json' --data '{\"messages\":[]}' \
             http://203.0.113.1/v1/messages; echo OK",
        );
        let err = verify_claude_resume_checked(&escaping, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        match &err {
            ClaudeVerifyError::Blocked { targets, .. } => {
                assert_eq!(targets, &["203.0.113.1".to_string()], "{err}");
            }
            other => panic!("expected Blocked, got {other}"),
        }
        assert!(err.to_string().contains("nothing was sent there"), "{err}");

        // A claude without --settings and --setting-sources is not run.
        let ran = dir.path().join("old-claude-ran");
        let old = stand_in_with_help(
            dir.path(),
            "old",
            "  --resume <id>  Resume",
            &format!("touch '{}'; echo OK", ran.display()),
        );
        let err = verify_claude_resume_checked(&old, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClaudeVerifyError::Unsupported { .. }),
            "{err}"
        );
        assert!(!ran.exists(), "the verification run did not start");

        // A `--help` that does not answer is a probe that failed, not a
        // claude that lacks the flags: the two refusals name different
        // causes, and the one about the installed version would send the
        // operator after the wrong thing. The 200 ms below is the probe's own
        // budget, so this case takes milliseconds rather than the 15 s
        // ceiling -- and it is the one place in these tests where squeezing
        // the probe is the point.
        let silent = dir.path().join("silent");
        std::fs::create_dir_all(&silent).unwrap();
        let unanswering = silent.join("claude");
        ah_test_process_tree::write_executable(&unanswering, "#!/bin/sh\nsleep 600\n").unwrap();
        let err = verify_claude_resume_checked(
            &unanswering,
            request,
            timeout,
            Duration::from_millis(200),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ClaudeVerifyError::HelpProbe { .. }), "{err}");
        assert!(err.to_string().contains("could not be run"), "{err}");

        // Routing managed settings refuse before claude runs at all.
        let err = verify_claude_resume_checked(
            &old,
            request,
            timeout,
            PROBE,
            Some((
                PathBuf::from("/managed/managed-settings.json"),
                "set ANTHROPIC_BASE_URL in env".into(),
            )),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ClaudeVerifyError::ManagedSettings { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("ANTHROPIC_BASE_URL"), "{err}");
        assert!(!ran.exists(), "nothing was run");
    }

    /// A `claude` that never finishes resuming (Claude Code 2.1.195 on a
    /// session with an assistant record that lacks `message.model`) is killed
    /// at the timeout, and the verification fails saying so, instead of
    /// hanging `ah session migrate --verify`.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_hanging_claude_is_killed_at_the_timeout_and_fails_verification() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let bytes = [
            entry("user", json!("FIRST prompt")),
            entry("assistant", json!([{"type": "text", "text": "LAST reply"}])),
        ]
        .join("\n");
        let request = ClaudeVerifyRequest {
            session_bytes: bytes.as_bytes(),
            session_id: "11111111-2222-4333-8444-555555555555",
            cwd: &cwd,
        };
        let pid_file = dir.path().join("hanging.pid");
        // `exec`: the process ah spawned is the one that hangs.
        let hanging = stand_in(
            dir.path(),
            "hanging",
            &format!("echo $$ > '{}'; exec sleep 600", pid_file.display()),
        );
        let timeout = Duration::from_secs(2);
        let started = std::time::Instant::now();
        let err = verify_claude_resume_checked(&hanging, request, timeout, PROBE, None)
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "returned at the timeout, not when the child finished: {:?}",
            started.elapsed()
        );
        assert!(
            matches!(err, ClaudeVerifyError::TimedOut { timeout: t, .. } if t == timeout),
            "{err}"
        );
        let message = err.to_string();
        assert!(
            message.contains("within 2s") && message.contains("stopped"),
            "{message}"
        );
        assert!(message.contains("not verified"), "{message}");

        // The hanging child was killed: gone, or a zombie awaiting its reaper.
        let pid = std::fs::read_to_string(&pid_file).expect("the stand-in ran");
        let pid = pid.trim();
        assert!(!pid.is_empty(), "vacuity guard: the stand-in wrote its pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ps = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .expect("run ps");
            let stat = String::from_utf8_lossy(&ps.stdout).trim().to_string();
            if stat.is_empty() || stat.starts_with('Z') {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the hanging claude (pid {pid}, state {stat}) is still running"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn proxied_hosts_are_reduced_to_the_host() {
        assert_eq!(
            proxied_host("CONNECT api.example.com:443 HTTP/1.1\r\nHost: x\r\n"),
            "api.example.com:443"
        );
        assert_eq!(
            proxied_host("POST http://203.0.113.1/v1/messages?beta=true HTTP/1.1\r\n"),
            "203.0.113.1"
        );
        assert_eq!(proxied_host("GET https://h:8443?x HTTP/1.1"), "h:8443");
        assert_eq!(proxied_host(""), "an unknown host");
    }

    /// Managed settings that set routing, credentials or proxies in `env`, or
    /// that cannot be read, are found; harmless ones are not.
    #[test]
    #[serial_test::parallel(env)]
    fn routing_managed_settings_are_found() {
        assert_eq!(
            managed_settings_routing(
                r#"{"permissions":{"deny":["Bash"]},"env":{"DISABLE_TELEMETRY":"1"}}"#
            ),
            None
        );
        assert_eq!(managed_settings_routing("{}"), None);
        assert_eq!(
            managed_settings_routing(
                r#"{"env":{"https_proxy":"http://p","ANTHROPIC_BASE_URL":"https://gw","X":"1"}}"#
            ),
            Some("set ANTHROPIC_BASE_URL, https_proxy in env".to_string())
        );
        for key in [
            "CLAUDE_CODE_USE_BEDROCK",
            "AWS_REGION",
            "ANTHROPIC_AUTH_TOKEN",
            "NO_PROXY",
            "CLOUD_ML_REGION",
        ] {
            assert!(
                managed_settings_routing(&json!({"env": {key: "1"}}).to_string()).is_some(),
                "{key}"
            );
        }
        assert!(managed_settings_routing("not json").is_some());
        assert!(managed_settings_routing("[]").is_some());

        let dir = tempfile::tempdir().unwrap();
        let managed = dir.path().join("ClaudeCode");
        std::fs::create_dir_all(managed.join("managed-settings.d")).unwrap();
        let dirs = vec![managed.clone(), dir.path().join("absent")];
        assert_eq!(
            find_routing_managed_settings(&dirs, None),
            None,
            "nothing there"
        );
        std::fs::write(
            managed.join("managed-settings.json"),
            r#"{"env":{"DISABLE_TELEMETRY":"1"}}"#,
        )
        .unwrap();
        std::fs::write(managed.join("managed-settings.d/10-ok.json"), "{}").unwrap();
        assert_eq!(
            find_routing_managed_settings(&dirs, None),
            None,
            "harmless settings"
        );
        std::fs::write(
            managed.join("managed-settings.d/20-gateway.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://gw.example"}}"#,
        )
        .unwrap();
        let (path, reason) = find_routing_managed_settings(&dirs, None).expect("drop-in found");
        assert!(
            path.ends_with("managed-settings.d/20-gateway.json"),
            "{}",
            path.display()
        );
        assert_eq!(reason, "set ANTHROPIC_BASE_URL in env");

        #[cfg(target_os = "macos")]
        {
            std::fs::remove_file(managed.join("managed-settings.d/20-gateway.json")).unwrap();
            let preferences = dir.path().join("Managed Preferences");
            std::fs::create_dir_all(preferences.join("someone")).unwrap();
            assert_eq!(
                find_routing_managed_settings(&dirs, Some(&preferences)),
                None
            );
            let plist = preferences
                .join("someone")
                .join(ah_recorder::claude_code_settings::MANAGED_PREFERENCES_FILE);
            std::fs::write(
                &plist,
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>env</key><dict>\
                 <key>ANTHROPIC_BASE_URL</key><string>https://gw.example</string></dict></dict></plist>\n",
            )
            .unwrap();
            let (path, reason) =
                find_routing_managed_settings(&dirs, Some(&preferences)).expect("plist found");
            assert_eq!(path, plist);
            assert_eq!(reason, "set ANTHROPIC_BASE_URL in env");
        }
    }
}
