// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mocked LLM provider every loop-mode test runs against.
//!
//! This is Agent Harbor's own `llm-api-proxy test-server`, loaded with a
//! scenario file: the same server `tests/ide-e2e/harness/src/harness/llm_mock.rs`
//! and `acp-client-runs-scenario`'s real-agent matrix use. Nothing about the
//! agent is simulated — the real `claude` / `codex` / … binary runs, resolves
//! its own credentials, parses its own argv and writes its own session files.
//! The only thing standing in for a real service is what the agent gets back
//! from the provider endpoint.
//!
//! The server also writes a REQUEST LOG, which is what the tests assert on: it
//! records what each agent actually sent upstream, so a test can prove both
//! that a prompt reached an agent AND that the agent spoke its own API dialect.

use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The line `llm-api-proxy test-server` prints once it is bound.
const PORT_ANNOUNCEMENT: &str = "[llm-api-proxy] Server listening on port ";

/// A running `llm-api-proxy test-server`.
pub struct LlmProxy {
    child: std::process::Child,
    base_url: String,
    request_log: PathBuf,
    /// Everything the server printed, for diagnosing a scenario that did not
    /// match — the server names the prompt it could not place.
    server_log: Arc<Mutex<String>>,
}

/// Resolve `llm-api-proxy` from explicit, Cargo, target, and PATH inputs.
pub(crate) fn resolve_proxy_binary(
    explicit_override: Option<&OsStr>,
    cargo_bin_exe: Option<&OsStr>,
    target_dir: &Path,
    path_fallback: Option<&Path>,
) -> Option<PathBuf> {
    crate::resolve_harness_binary(
        "llm-api-proxy",
        explicit_override,
        cargo_bin_exe,
        target_dir,
        path_fallback,
    )
}

/// The `llm-api-proxy` binary, or `None` when it has not been built.
pub fn proxy_binary() -> Option<PathBuf> {
    let explicit_override = std::env::var_os("LLM_API_PROXY_BIN");
    let cargo_bin_exe = std::env::var_os("CARGO_BIN_EXE_llm-api-proxy");
    let path_fallback = explicit_override
        .is_none()
        .then(|| which::which("llm-api-proxy").ok())
        .flatten();
    resolve_proxy_binary(
        explicit_override.as_deref(),
        cargo_bin_exe.as_deref(),
        ah_test_paths::target_dir(),
        path_fallback.as_deref(),
    )
}

impl LlmProxy {
    /// Start a server for `scenario_path`, serving `agent`'s tool profile.
    ///
    /// `--port 0` and the port announcement rather than a fixed port: the whole
    /// matrix runs concurrently, and a fixed port would make one test's server
    /// answer another test's agent.
    ///
    /// No `--backend-style` is passed, deliberately. Without it the server
    /// answers in whatever dialect the CLIENT spoke (`get_response_format`
    /// falls back to the client format), so ONE scenario file serves an
    /// Anthropic-dialect agent and an OpenAI-dialect agent alike — and the
    /// request log still shows which dialect each agent actually used, which is
    /// how the matrix proves its cases are genuinely different agents.
    ///
    /// `workspace` is handed to the server as `--scenario-define workspace_root=…`.
    /// It is not decoration: an agent whose scenario names a file by a
    /// WORKSPACE-RELATIVE path — which is how every loop-mode scenario names the
    /// documents a phase writes — has that path resolved by the server for the
    /// agents whose tool contract requires an absolute one (amp rejects a
    /// relative path outright). Without it the server falls back to its OWN
    /// working directory, which under `cargo nextest` is this crate's source
    /// directory: a run then wrote `specs/demo/Architecture.md` and
    /// `previews/*/logo.svg` into the repository instead of into the temporary
    /// workspace, and the assertions read a workspace that stayed empty.
    pub fn start(
        scenario_path: &Path,
        agent: &str,
        evidence_dir: &Path,
        workspace: &Path,
    ) -> Result<Self> {
        let binary = proxy_binary().context(
            "the `llm-api-proxy` binary has not been built; run `cargo build -p llm-api-proxy`",
        )?;
        std::fs::create_dir_all(evidence_dir)
            .with_context(|| format!("create {}", evidence_dir.display()))?;
        let request_log = evidence_dir.join("upstream-requests.jsonl");

        let mut command = std::process::Command::new(&binary);
        command
            .arg("test-server")
            .arg("--port")
            .arg("0")
            .arg("--scenario-file")
            .arg(scenario_path)
            .arg("--agent-type")
            .arg(agent)
            .arg("--scenario-define")
            .arg(format!("workspace_root={}", workspace.display()))
            .arg("--request-log")
            .arg(&request_log)
            .arg("--log-body")
            .arg("--log-responses")
            .arg("--minimize-logs")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = command
            .spawn()
            .with_context(|| format!("spawn {} test-server", binary.display()))?;

        let server_log = Arc::new(Mutex::new(String::new()));
        // stderr carries the server's own tracing output, including the
        // "Pending userInput did not match request content" that a drifted
        // scenario produces. Drained on its own thread so a full pipe cannot
        // wedge the server mid-run.
        if let Some(stderr) = child.stderr.take() {
            let sink = Arc::clone(&server_log);
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut log = sink.lock().expect("server log");
                    log.push_str(&line);
                    log.push('\n');
                }
            });
        }

        let stdout = child.stdout.take().context("capture test-server stdout")?;
        let (port, reader) = discover_port(stdout, Arc::clone(&server_log))?;
        drop(reader);

        let proxy = Self {
            child,
            base_url: format!("http://127.0.0.1:{port}"),
            request_log,
            server_log,
        };
        proxy.wait_ready()?;
        Ok(proxy)
    }

    /// The server's root.
    ///
    /// Deliberately NOT version-prefixed: how much of the path an agent
    /// composes for itself differs per CLI, so the prefix is added per agent
    /// by `provider_base_url` rather than baked in here.
    pub fn root_url(&self) -> &str {
        &self.base_url
    }

    pub fn request_log_path(&self) -> &Path {
        &self.request_log
    }

    /// What the server itself reported, for a failure message.
    pub fn server_log(&self) -> String {
        self.server_log.lock().expect("server log").clone()
    }

    fn wait_ready(&self) -> Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if ureq::get(&format!("{}/health", self.base_url))
                .timeout(std::time::Duration::from_secs(2))
                .call()
                .is_ok()
            {
                return Ok(());
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "llm-api-proxy never became healthy at {}/health:\n{}",
                self.base_url,
                self.server_log()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

impl Drop for LlmProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Read the server's stdout until it announces its port, then keep draining.
fn discover_port(
    stdout: std::process::ChildStdout,
    sink: Arc<Mutex<String>>,
) -> Result<(u16, std::thread::JoinHandle<()>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut announced = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if !announced {
                if let Some(port) = line.strip_prefix(PORT_ANNOUNCEMENT) {
                    if let Ok(port) = port.trim().parse::<u16>() {
                        announced = true;
                        let _ = tx.send(port);
                    }
                }
            }
            let mut log = sink.lock().expect("server log");
            log.push_str(&line);
            log.push('\n');
        }
    });

    let port = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .context("llm-api-proxy exited before announcing its listening port")?;
    Ok((port, handle))
}

/// One entry in the server's request log.
#[derive(Debug, Clone)]
pub struct UpstreamRequest {
    /// The path the agent POSTed to — `/v1/messages` for the Anthropic dialect,
    /// `/v1/responses` or `/v1/chat/completions` for the OpenAI ones.
    pub path: String,
    /// The agent type the server LABELLED the request with.
    ///
    /// NOT evidence about which CLI sent it: the server takes this from its own
    /// `--agent-type` flag, which the harness sets to the agent the CASE names.
    /// A request some other agent sent into the same server is labelled with the
    /// case's agent all the same, which is exactly why a case that ran the wrong
    /// agent could pass. Use [`Self::attributed_agent`] for attribution.
    pub agent: Option<String>,
    /// The wire protocol the server recorded — `chat` for an LLM request,
    /// `amp` for a frame of Amp's thread-actor protocol.
    pub wire: Option<String>,
    /// The request body, as the agent sent it.
    pub body: serde_json::Value,
}

/// The model id carried by a request, when it names one.
fn model_of(body: &serde_json::Value) -> &str {
    body.get("model").and_then(|m| m.as_str()).unwrap_or_default()
}

impl UpstreamRequest {
    /// Which agent CLI actually sent this request, when it can be told.
    ///
    /// This is the matrix's own evidence that its cases are different agents,
    /// and it has to POSITIVELY discriminate all five — a per-case check that
    /// degrades to "something reached the mock" for three of them is how eight
    /// cases ran `claude` under four other names without failing.
    ///
    /// Every signature below is transcribed from a real request this harness
    /// captured, not guessed:
    ///
    /// - **amp** speaks its own thread-actor protocol and does its inference
    ///   SERVER-SIDE, so it never sends an LLM request at all; its frames are
    ///   recorded with `wire: amp`, which no LLM client produces.
    /// - **claude** is the only Anthropic-dialect client of the five —
    ///   `/v1/messages`, `model: claude-…`.
    /// - **codex** is the only Responses-API client — `/v1/responses`.
    /// - **gemini** and **copilot** are NOT separable by path: pointed at a
    ///   custom base URL Gemini CLI speaks OpenAI-compatible chat completions,
    ///   on exactly the route Copilot's BYOK provider uses. They are separated
    ///   by what each CLI says about ITSELF in its own system prompt —
    ///   "You are Gemini CLI…" against "You are the GitHub Copilot CLI…" — with
    ///   the model id as a second, independent signal (`gemini-3.5-flash`;
    ///   Gemini ignores the model the harness configures and uses its own).
    ///
    /// `None` means "this request carries no signature" — a housekeeping call
    /// with no system prompt, say. It is deliberately NOT "some other agent":
    /// an unattributable request must not fail a case, only an attributable one
    /// naming a DIFFERENT agent may.
    pub fn attributed_agent(&self) -> Option<&'static str> {
        if self.wire.as_deref() == Some("amp") {
            return Some("amp");
        }
        let model = model_of(&self.body);
        if self.path.contains("/messages") || model.starts_with("claude") {
            return Some("claude");
        }
        if self.path.contains("/responses") {
            return Some("codex");
        }
        let system = self.system_text();
        if system.contains("You are Gemini CLI") || model.starts_with("gemini") {
            return Some("gemini");
        }
        if system.contains("GitHub Copilot CLI") {
            return Some("copilot");
        }
        None
    }

    /// The API dialect this request was written in.
    ///
    /// Derived from the WIRE SHAPE rather than from anything the harness told
    /// the server, so it is evidence about the agent: an Anthropic client POSTs
    /// `/v1/messages` with a top-level `system`, an OpenAI client POSTs
    /// `/v1/responses` or `/v1/chat/completions`.
    pub fn dialect(&self) -> &'static str {
        if self.path.contains("/messages") {
            "anthropic"
        } else if self.path.contains("/responses") || self.path.contains("/chat/completions") {
            "openai"
        } else {
            "unknown"
        }
    }

    /// Every user-authored text block in the request, in order.
    pub fn user_texts(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_role_texts(&self.body, "user", &mut out);
        out
    }

    /// Whether the request also carries model output — i.e. it is a follow-up
    /// turn in a conversation rather than the opening one.
    pub fn has_assistant_turn(&self) -> bool {
        let mut out = Vec::new();
        collect_role_texts(&self.body, "assistant", &mut out);
        !out.is_empty()
    }

    /// Whether this request is the agent's own HOUSEKEEPING rather than the
    /// loop's prompt.
    ///
    /// An agent titles or summarizes its own session by sending that session
    /// back to the model wrapped in `<session>` tags. The wrapped text is the
    /// loop's prompt, so a trace that counted these would see every agent run
    /// twice — and "a supervisor that ended cleanly must not be relaunched"
    /// would fail on an agent that was launched exactly once.
    pub fn is_agent_housekeeping(&self) -> bool {
        self.user_texts().iter().any(|text| text.contains("<session>"))
    }

    /// Whether this is the FIRST request of an agent run.
    ///
    /// One agent invocation produces a whole conversation — the opening turn
    /// plus one follow-up per tool result — so counting requests would count
    /// turns rather than launches. The opening turn is the one the model has
    /// not spoken in yet.
    ///
    /// Defined by the ABSENCE of model output rather than by the number of
    /// conversation items, because the item count is an agent's own business:
    /// Claude Code's opening turn carries two (the prompt plus a per-turn
    /// system reminder) while its session-title housekeeping carries one, so a
    /// count-based rule identifies exactly the wrong request. A follow-up is
    /// unambiguous in every dialect: a tool result can only exist after the
    /// model asked for the tool.
    pub fn is_conversation_opening(&self) -> bool {
        !self.has_assistant_turn()
    }

    /// The system prompt, if the request carries one.
    pub fn system_text(&self) -> String {
        let mut out = Vec::new();
        if let Some(system) = self.body.get("system") {
            collect_text(system, &mut out);
        }
        if let Some(instructions) = self.body.get("instructions") {
            collect_text(instructions, &mut out);
        }
        collect_role_texts(&self.body, "system", &mut out);
        out.join("\n")
    }
}

/// Collect every `text` under a message whose `role` is `role`.
///
/// Written as a walk rather than against one schema because the three dialects
/// nest the same information differently: Anthropic `messages[].content[].text`,
/// OpenAI chat `messages[].content` (a bare string), OpenAI responses
/// `input[].content[].text`.
fn collect_role_texts(value: &serde_json::Value, role: &str, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if map.get("role").and_then(|r| r.as_str()) == Some(role) {
                if let Some(content) = map.get("content") {
                    collect_text(content, out);
                }
            }
            for (key, nested) in map {
                if key == "content" {
                    continue;
                }
                collect_role_texts(nested, role, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_role_texts(item, role, out);
            }
        }
        _ => {}
    }
}

fn collect_text(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_text(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(|t| t.as_str()) {
                out.push(text.to_string());
            }
        }
        _ => {}
    }
}

/// Parse the server's request log.
///
/// The log is a stream of pretty-printed-or-minimized JSON objects rather than
/// strict one-per-line JSONL, so it is read with a streaming decoder.
///
/// Consecutive byte-identical entries are COLLAPSED. The server tees a request
/// through two sinks — the MITM recorder and the scenario player — so every
/// request lands in the log twice; counting the raw entries would double every
/// count a test makes.
pub fn read_request_log(path: &Path) -> Vec<UpstreamRequest> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out: Vec<UpstreamRequest> = Vec::new();
    let mut stream = serde_json::Deserializer::from_str(&text).into_iter::<serde_json::Value>();
    for value in stream.by_ref() {
        let Ok(value) = value else { break };
        // Response entries carry `sse_data`/`status` and no request body.
        let Some(body) = value.get("body") else {
            continue;
        };
        let request = UpstreamRequest {
            path: value.get("path").and_then(|p| p.as_str()).unwrap_or_default().to_string(),
            agent: value.get("agent").and_then(|a| a.as_str()).map(str::to_string),
            wire: value.get("wire").and_then(|w| w.as_str()).map(str::to_string),
            body: body.clone(),
        };
        if out
            .last()
            .is_some_and(|last| last.path == request.path && last.body == request.body)
        {
            continue;
        }
        out.push(request);
    }
    out
}

/// One RESPONSE the mocked provider served, as it recorded it.
///
/// The request log's counterpart. A request proves what the agent sent; a
/// response proves what the provider ANSWERED — which is the only place a
/// scripted directive like per-turn token usage is observable end to end,
/// because the numbers never appear in any prompt.
#[derive(Debug, Clone)]
pub struct UpstreamResponse {
    pub status: u64,
    pub payload: serde_json::Value,
    pub sse_data: Option<String>,
}

impl UpstreamResponse {
    /// Every `usage` object this response carries, payload and SSE alike.
    pub fn usage_blocks(&self) -> Vec<serde_json::Value> {
        fn collect(value: &serde_json::Value, out: &mut Vec<serde_json::Value>) {
            match value {
                serde_json::Value::Array(items) => items.iter().for_each(|i| collect(i, out)),
                serde_json::Value::Object(map) => {
                    if let Some(usage) = map.get("usage").filter(|u| u.is_object()) {
                        out.push(usage.clone());
                    }
                    map.values().for_each(|nested| collect(nested, out));
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        collect(&self.payload, &mut out);
        if let Some(sse) = self.sse_data.as_deref() {
            for line in sse.lines() {
                let Some(data) = line.strip_prefix("data:").map(str::trim) else {
                    continue;
                };
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                if let Ok(event) = serde_json::from_str::<serde_json::Value>(data) {
                    collect(&event, &mut out);
                }
            }
        }
        out
    }
}

/// Parse the RESPONSE entries out of the server's log.
///
/// Same file and same streaming decoder as [`read_request_log`]; the entries
/// are told apart by `type`, which the server stamps.
pub fn read_response_log(path: &Path) -> Vec<UpstreamResponse> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stream = serde_json::Deserializer::from_str(&text).into_iter::<serde_json::Value>();
    for value in stream.by_ref() {
        let Ok(value) = value else { break };
        if value.get("type").and_then(|t| t.as_str()) != Some("response") {
            continue;
        }
        out.push(UpstreamResponse {
            status: value.get("status").and_then(|s| s.as_u64()).unwrap_or_default(),
            payload: value.get("response").cloned().unwrap_or(serde_json::Value::Null),
            sse_data: value.get("sse_data").and_then(|s| s.as_str()).map(str::to_string),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scripted `usage` is read back off the response, in whichever place the
    /// dialect puts it.
    #[test]
    fn a_scripted_usage_is_recovered_from_a_payload_and_from_a_stream() {
        let payload = UpstreamResponse {
            status: 200,
            payload: serde_json::json!({
                "usage": {"prompt_tokens": 41000, "completion_tokens": 850}
            }),
            sse_data: None,
        };
        assert_eq!(payload.usage_blocks().len(), 1);
        assert_eq!(payload.usage_blocks()[0]["prompt_tokens"], 41000);

        let streamed = UpstreamResponse {
            status: 200,
            payload: serde_json::Value::Null,
            sse_data: Some(
                "event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":41000,\
                 \"output_tokens\":850}}}\n\ndata: [DONE]\n\n"
                    .to_string(),
            ),
        };
        let blocks = streamed.usage_blocks();
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        assert_eq!(blocks[0]["input_tokens"], 41000);
        assert_eq!(blocks[0]["output_tokens"], 850);
    }

    #[test]
    fn an_anthropic_request_is_recognised_by_its_path_and_its_user_text_read_back() {
        let request = UpstreamRequest {
            path: "/v1/messages".to_string(),
            agent: Some("claude-code".to_string()),
            wire: Some("chat".to_string()),
            body: serde_json::json!({
                "system": [{"type": "text", "text": "SYSTEM"}],
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "ASK ME"}]}
                ]
            }),
        };
        assert_eq!(request.dialect(), "anthropic");
        assert_eq!(request.user_texts(), vec!["ASK ME".to_string()]);
        assert!(request.system_text().contains("SYSTEM"));
        assert!(!request.has_assistant_turn());
        assert!(request.is_conversation_opening());
        assert!(!request.is_agent_housekeeping());
    }

    /// An opening turn is recognised by the absence of MODEL OUTPUT, not by the
    /// number of conversation items.
    ///
    /// Claude Code's opening turn carries a per-turn system reminder beside the
    /// prompt, so it has two items — while the session-title housekeeping it
    /// sends alongside carries one. A count-based rule picks exactly the wrong
    /// request, and every "this agent ran once" assertion then reads the
    /// agent's own bookkeeping instead of the loop's prompt.
    #[test]
    fn an_opening_turn_is_recognised_even_when_it_carries_a_system_reminder() {
        let opening = UpstreamRequest {
            path: "/v1/messages".to_string(),
            agent: Some("claude-code".to_string()),
            wire: Some("chat".to_string()),
            body: serde_json::json!({
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "THE PROMPT"}]},
                    {"role": "system", "content": "per-turn reminder"}
                ]
            }),
        };
        assert!(opening.is_conversation_opening());

        // A tool result comes back as a USER message, so "one user message"
        // cannot distinguish a follow-up either — the assistant's tool_use is
        // what marks it.
        let follow_up = UpstreamRequest {
            path: "/v1/messages".to_string(),
            agent: Some("claude-code".to_string()),
            wire: Some("chat".to_string()),
            body: serde_json::json!({
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "THE PROMPT"}]},
                    {"role": "assistant", "content": [{"type": "text", "text": "using a tool"}]},
                    {"role": "user", "content": [{"type": "text", "text": "tool result"}]}
                ]
            }),
        };
        assert!(!follow_up.is_conversation_opening());
    }

    /// An agent titling its own session is not the loop's prompt.
    #[test]
    fn a_session_wrapped_request_is_the_agents_own_housekeeping() {
        let housekeeping = UpstreamRequest {
            path: "/v1/messages".to_string(),
            agent: Some("claude-code".to_string()),
            wire: Some("chat".to_string()),
            body: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{"type": "text", "text": "<session>\nTHE PROMPT\n</session>"}]
                }]
            }),
        };
        assert!(housekeeping.is_agent_housekeeping());
    }

    #[test]
    fn an_openai_responses_request_is_recognised_and_its_input_text_read_back() {
        let request = UpstreamRequest {
            path: "/v1/responses".to_string(),
            agent: Some("codex".to_string()),
            wire: Some("chat".to_string()),
            body: serde_json::json!({
                "instructions": "SYSTEM",
                "input": [
                    {"role": "user", "content": [{"type": "input_text", "text": "ASK ME"}]},
                    {"role": "assistant", "content": [{"type": "output_text", "text": "DONE"}]}
                ]
            }),
        };
        assert_eq!(request.dialect(), "openai");
        assert_eq!(request.user_texts(), vec!["ASK ME".to_string()]);
        assert!(
            request.has_assistant_turn(),
            "a request carrying model output is a follow-up turn, not an opening one"
        );
        assert!(!request.is_conversation_opening());
    }

    #[test]
    fn an_openai_chat_request_with_bare_string_content_is_read_back() {
        let request = UpstreamRequest {
            path: "/v1/chat/completions".to_string(),
            agent: None,
            wire: Some("chat".to_string()),
            body: serde_json::json!({
                "messages": [
                    {"role": "system", "content": "SYSTEM"},
                    {"role": "user", "content": "ASK ME"}
                ]
            }),
        };
        assert_eq!(request.dialect(), "openai");
        assert_eq!(request.user_texts(), vec!["ASK ME".to_string()]);
        assert!(request.system_text().contains("SYSTEM"));
    }

    /// A request captured from each of the five CLIs, reduced to the fields the
    /// attribution reads.
    ///
    /// Every one of these is transcribed from a real request this harness
    /// recorded — the model ids and the system-prompt openings are the agents'
    /// own, not the harness's — so a CLI that changes how it identifies itself
    /// breaks this test rather than silently making a matrix case vacuous.
    fn captured(agent: &str) -> UpstreamRequest {
        match agent {
            "amp" => UpstreamRequest {
                path: "/api/thread-actors/append-user-msg".to_string(),
                agent: Some("amp".to_string()),
                wire: Some("amp".to_string()),
                body: serde_json::json!({"messages": [{"role": "user", "content": "ASK"}]}),
            },
            "claude" => UpstreamRequest {
                path: "/v1/messages".to_string(),
                agent: Some("claude".to_string()),
                wire: Some("chat".to_string()),
                body: serde_json::json!({
                    "model": "claude-opus-5",
                    "system": [{"type": "text", "text":
                        "You are a Claude agent, built on Anthropic's Claude Agent SDK."}],
                    "messages": [{"role": "user", "content": "ASK"}]
                }),
            },
            "codex" => UpstreamRequest {
                path: "/v1/responses".to_string(),
                agent: Some("codex".to_string()),
                wire: Some("chat".to_string()),
                body: serde_json::json!({
                    "model": "gpt-5.6-sol",
                    "input": [{"role": "user", "content": [{"type": "input_text", "text": "ASK"}]}]
                }),
            },
            "copilot" => UpstreamRequest {
                path: "/v1/chat/completions".to_string(),
                agent: Some("copilot".to_string()),
                wire: Some("chat".to_string()),
                body: serde_json::json!({
                    "model": "gpt-3.5-turbo",
                    "messages": [
                        {"role": "system", "content":
                            "You are the GitHub Copilot CLI, a terminal assistant built by GitHub."},
                        {"role": "user", "content": "ASK"}
                    ]
                }),
            },
            "gemini" => UpstreamRequest {
                path: "/v1/chat/completions".to_string(),
                agent: Some("gemini".to_string()),
                wire: Some("chat".to_string()),
                body: serde_json::json!({
                    "model": "gemini-3.5-flash",
                    "messages": [
                        {"role": "system", "content":
                            "You are Gemini CLI, an autonomous CLI agent specializing in \
                             software engineering tasks."},
                        {"role": "user", "content": "ASK"}
                    ]
                }),
            },
            other => panic!("no captured request for `{other}`"),
        }
    }

    /// EVERY supported agent is positively told apart from every other.
    ///
    /// The point the whole per-agent matrix rests on. Before this, attribution
    /// was "does the wire shape match a table with three holes in it", and for
    /// `copilot`, `gemini` and `amp` it degraded to "some traffic arrived" —
    /// which is how eight cases ran `claude` under four other names and passed.
    #[test]
    fn every_supported_agent_is_positively_told_apart_from_every_other() {
        for agent in crate::SUPPORTED_AGENTS {
            assert_eq!(
                captured(agent).attributed_agent(),
                Some(*agent),
                "`{agent}`'s own request must be attributed to it"
            );
        }
    }

    /// `gemini` and `copilot` are NOT separable by route, and the attribution
    /// must not pretend otherwise.
    ///
    /// Pointed at a custom base URL Gemini CLI speaks OpenAI-compatible chat
    /// completions — the same `/v1/chat/completions` Copilot's BYOK provider
    /// uses — so path alone attributes one of them to the other. What separates
    /// them is what each says about itself.
    #[test]
    fn gemini_and_copilot_share_a_route_and_are_separated_by_their_own_words() {
        let gemini = captured("gemini");
        let copilot = captured("copilot");
        assert_eq!(gemini.path, copilot.path);
        assert_eq!(gemini.dialect(), copilot.dialect());
        assert_eq!(gemini.attributed_agent(), Some("gemini"));
        assert_eq!(copilot.attributed_agent(), Some("copilot"));
    }

    /// A request with no signature is UNATTRIBUTED, not "some other agent".
    ///
    /// An agent's own housekeeping can arrive without a system prompt or a
    /// recognisable model, and failing a case on that would make the assertion
    /// flaky rather than strict. Only a request that positively names a
    /// DIFFERENT agent is evidence of the wrong agent running.
    #[test]
    fn a_request_carrying_no_signature_is_unattributed_rather_than_foreign() {
        let anonymous = UpstreamRequest {
            path: "/v1/chat/completions".to_string(),
            agent: Some("copilot".to_string()),
            wire: Some("chat".to_string()),
            body: serde_json::json!({"messages": [{"role": "user", "content": "ASK"}]}),
        };
        assert_eq!(anonymous.attributed_agent(), None);
    }
}
