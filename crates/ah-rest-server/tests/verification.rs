// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry-Observability-Export M5 verification: one Manager ->
//! Implementer + Reviewer campaign, run by the real server, exports one
//! connected W3C trace to an OTLP collector, with accurate cost and nothing of
//! an injected secret
//! (`specs/OpenTelemetry-Observability-Export.md` § "Architecture &
//! Distributed Trace Hierarchy", § "Exporter Lifecycle", § "Outbound Secret
//! Shielding Guarantee").
//!
//! What runs is the production path of a REST campaign:
//!
//! - `POST /api/v1/tasks` creates the Manager session; the real executor
//!   launches it as `ah agent record --headless --passthrough -- ah claude
//!   …`, the headless passthrough recorder around the `ah claude` direct
//!   launcher, which wraps the agent in the transparent request capture
//!   (`llm-api-proxy raw-tls-mitm-launch`, the command-trace shim and the
//!   MITM).
//! - The Manager spawns an Implementer and a Reviewer through
//!   `spawnSession` (`POST /api/v1/tasks/{id}/sub-sessions` with the task's
//!   SDK token, naming itself as the parent); the executor launches each the
//!   same way, deriving its `AH_TRACEPARENT` from the campaign root.
//! - Each session's `[telemetry.otel]` table comes from its workspace's
//!   `.agents/config.toml` through the executor's layered resolution
//!   (`AH_TELEMETRY_OTEL`); the recorders, the MITM proxies and the
//!   executor's `ah.campaign` span all export to the collector.
//!
//! Asserted at the collector: every span shares the campaign `trace_id`; the
//! parent-child DAG reconstructed from the received spans is `ah.campaign` ->
//! `ah.session` x3 (Manager, and both sub-sessions with
//! `ah.parent_session_id` = the Manager) -> `ah.turn` -> the LLM spans and
//! `ah.command_exec`; every LLM span's `ah.cost.usd` equals the built-in
//! price table's price of the usage the provider reported; the recorders
//! counted at least one prevented halt (`ah.anti_halting.recoveries`); the
//! shield replaced the injected canary (`ah.secret_shield.redactions_applied`);
//! and — the negative control — the canary's bytes appear nowhere in the raw
//! serialized OTLP requests.
//!
//! Not asserted, and why:
//!
//! - **`ah.active_proxy.transaction`.** The plan's trace includes the Active
//!   Proxy's tool-repair transaction spans, but `llm-api-proxy` does not run
//!   the Active Proxy yet: that integration is Active-Proxy milestone M5
//!   (`milestones/Active-Proxy.milestones.org`, planned), and
//!   `llm-api-proxy` does not depend on `ah-active-proxy`. Synthesising the
//!   span here, or calling `ah-active-proxy` from the test, would verify the
//!   test, not the product. Add the assertion when Active-Proxy M5 lands.
//! - **The agent's own commands and their CoW snapshots.** On a REST launch the
//!   passthrough recorder's "agent" is the `ah <agent>` launcher it spawned, so
//!   the `ah.command_exec` spans it exports are the launcher's children (the
//!   agent CLI and the capture wrapper), not the commands the agent runs, and
//!   none carries `ah.snapshot.pre_id` / `post_id`
//!   (`issues/2026-11-10-the-recorder-takes-the-launcher-for-the-agent-so-commands-an-ah-launched-agent-runs-trigger-no-snapshots.org`).
//!   The test asserts what is true today — every command span sits under a
//!   turn of a session of the campaign — and no snapshot attribute.
//! - **`ah.proxy.credential_wait`.** Credential rotation exists only in the
//!   base-URL proxy (`proxy.rs`), and no REST launch routes a session's
//!   traffic through it with the session's trace context; the transparent
//!   MITM every REST session uses never rotates credentials
//!   (`issues/2026-11-10-credential-rotation-never-reaches-a-rest-sessions-trace.org`).
//!   The prevented halt this campaign exercises is the MITM's absorption of a
//!   provider overload (`ProxyRateLimitAbsorbed`, an `ah.proxy.rate_limit_wait`
//!   child span), which is the transparent path's recovery.
//!
//! Mocks, and why (the only two the plan allows):
//!
//! - **The provider-shaped LLM scenario server** (`ScenarioProvider`, this
//!   file): a local Anthropic Messages / OpenAI Responses endpoint answering
//!   a fixed script per role, with exact usage, an overload to absorb and
//!   the canary in a scripted command. Hermetic tests never reach a real
//!   provider (`specs/LLM-Request-Capture.md`), and the asserted cost needs
//!   known usage.
//! - **The in-process OTLP collector** (`ah_otel::test_support::OtlpHttpReceiver`):
//!   the assertions are about what a collector receives.
//!
//! The agents are scripted against the scenario server: the agent CLI the
//! `ah claude` / `ah codex` launchers run (`AH_CLAUDE_BINARY` /
//! `AH_CODEX_BINARY`) is `scenario-agent.py`, a minimal tool loop that sends
//! the conversation to the provider endpoint the launcher configured, runs
//! the `bash` commands the provider's answers name as its own child processes
//! and calls `spawnSession` for the `spawn_session` tool — it holds no script
//! of its own, everything it does is the scenario's. It is a third stand-in
//! beyond the plan's two allowed mocks: other e2e tests run the real `claude`
//! and `codex` from the dev shell with placeholder keys against
//! `llm-api-proxy test-server` scenarios (for example
//! `tests/e2e-tests/acp-client-runs-scenario/tests/rest_cache_warmth.rs`), so
//! whether this test must do the same is an open decision recorded in the
//! milestone's Outstanding Tasks. Everything else is real: the server,
//! its executor and sub-session path, `ah`, the recorders, the transparent
//! capture with its MITM and shim, the exporters and the shields.

#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_otel::proto::tonic::trace::v1::Span;
use ah_otel::test_support::{OtlpHttpReceiver, span_int_attribute, span_string_attribute};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tokio::task::JoinHandle;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// How long the whole campaign may take.
const CAMPAIGN_DEADLINE: Duration = Duration::from_secs(420);

/// The models the scenario answers as (priced by the built-in table).
const ANTHROPIC_MODEL: &str = "claude-sonnet-4-5";
const OPENAI_MODEL: &str = "gpt-5.5";

/// The scripted agent: a minimal tool loop driven entirely by the provider's
/// answers (see the module documentation).
const SCENARIO_AGENT: &str = r#"#!/usr/bin/env python3
# A scenario-driven stand-in for an agent CLI (OpenTelemetry M5 verification).
# It sends the conversation to the provider endpoint its launcher configured,
# runs the `bash` commands the answers name as its own child processes, calls
# spawnSession for `spawn_session`, and stops when an answer names no tool.
import json, os, ssl, subprocess, sys, time, urllib.request

argv = sys.argv[1:]
if "--version" in argv or "-V" in argv or "-v" in argv:
    if os.path.basename(sys.argv[0]).startswith("codex"):
        print("codex-cli 0.144.0")
    else:
        print("2.1.0 (Claude Code)")
    sys.exit(0)

log_path = os.environ.get("M5_AGENT_LOG")
def log(message):
    if log_path:
        with open(log_path, "a") as f:
            f.write(f"[{os.getpid()} {os.environ.get('AH_SESSION_ID', '?')}] {message}\n")

prompt = None
if "--" in argv:
    prompt = " ".join(argv[argv.index("--") + 1:])
if not prompt and not sys.stdin.isatty():
    prompt = sys.stdin.read()
if not prompt:
    marked = [a for a in argv if "ROLE:" in a]
    prompt = marked[-1] if marked else ""
prompt = (prompt or "").strip()
log(f"argv={argv!r} prompt={prompt[:80]!r}")

no_proxy = urllib.request.ProxyHandler({})
ca = (os.environ.get("AH_RAW_TLS_MITM_CA_CERT") or os.environ.get("SSL_CERT_FILE")
      or os.environ.get("CODEX_CA_CERTIFICATE"))
context = ssl.create_default_context(cafile=ca) if ca else ssl.create_default_context()
local = urllib.request.build_opener(no_proxy)

anthropic = os.environ.get("ANTHROPIC_BASE_URL")
openai = os.environ.get("OPENAI_BASE_URL")
if anthropic:
    # Claude's launcher points the agent at the capture's MITM directly.
    provider = urllib.request.build_opener(no_proxy, urllib.request.HTTPSHandler(context=context))
elif openai:
    # Codex's launcher keeps the provider origin and routes it through the
    # capture's proxy environment (HTTPS_PROXY), as Codex's own client does.
    provider = urllib.request.build_opener(urllib.request.ProxyHandler(),
                                           urllib.request.HTTPSHandler(context=context))
else:
    log("no provider endpoint: the launch configured none")
    sys.exit(3)

def post(url, payload, headers):
    request = urllib.request.Request(url, data=json.dumps(payload).encode(), method="POST",
                                     headers={"content-type": "application/json", **headers})
    for attempt in range(20):
        try:
            with provider.open(request, timeout=60) as response:
                return json.loads(response.read())
        except urllib.error.HTTPError as error:
            log(f"provider answered {error.code}; retrying")
            time.sleep(0.5)
    raise SystemExit("the provider never answered")

def spawn(role, sub_prompt, agent=None):
    sdk = json.load(open(os.environ["M5_SDK_FILE"]))
    request_body = {"role": role, "prompt": sub_prompt,
                    "parentSessionIds": [os.environ["AH_SESSION_ID"]],
                    "workingCopy": "in-place"}
    if agent:
        request_body["agent"] = agent
    body = json.dumps(request_body).encode()
    request = urllib.request.Request(
        sdk["baseUrl"] + "/tasks/" + sdk["taskId"] + "/sub-sessions", data=body, method="POST",
        headers={"content-type": "application/json",
                 "authorization": "AhSdkToken " + sdk["token"]})
    with local.open(request, timeout=60) as response:
        return response.read().decode()

def run_tool(name, arguments):
    if name == "bash":
        done = subprocess.run(["/bin/sh", "-c", arguments["command"]],
                              capture_output=True, text=True)
        output = f"exit {done.returncode}: {done.stdout}{done.stderr}"
    elif name == "spawn_session":
        output = spawn(arguments["role"], arguments["prompt"], arguments.get("agent"))
    else:
        output = "unknown tool"
    log(f"{name} -> {output[:200]!r}")
    return output

if anthropic:
    messages = [{"role": "user", "content": prompt}]
    for step in range(8):
        answer = post(anthropic.rstrip("/") + "/v1/messages",
                      {"model": "claude-sonnet-4-5", "max_tokens": 1024, "messages": messages},
                      {"anthropic-version": "2023-06-01",
                       "x-api-key": os.environ.get("ANTHROPIC_API_KEY", "")})
        messages.append({"role": "assistant", "content": answer["content"]})
        tools = [b for b in answer["content"] if b.get("type") == "tool_use"]
        if not tools:
            break
        messages.append({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": t["id"], "content": run_tool(t["name"], t["input"])}
            for t in tools]})
else:
    items = [{"role": "user", "content": prompt}]
    key = os.environ.get("OPENAI_API_KEY") or os.environ.get("CODEX_API_KEY", "")
    for step in range(8):
        answer = post(openai.rstrip("/") + "/responses",
                      {"model": "gpt-5.5", "input": items},
                      {"authorization": "Bearer " + key})
        items.extend(answer["output"])
        calls = [o for o in answer["output"] if o.get("type") == "function_call"]
        if not calls:
            break
        for call in calls:
            items.append({"type": "function_call_output", "call_id": call["call_id"],
                          "output": run_tool(call["name"], json.loads(call["arguments"]))})
log("end of turn")
print("done")
"#;

/// One scripted answer.
#[derive(Clone)]
enum Step {
    /// Tool calls: `(name, input)`.
    Tools(Vec<(&'static str, serde_json::Value)>),
    /// The end of the turn.
    Done,
}

/// The provider-shaped scenario server's state: the script per role, how far
/// each role got, and the usage it reported (for the cost assertion).
#[derive(Default)]
struct ScenarioState {
    scripts: HashMap<&'static str, Vec<Step>>,
    /// How many answers each role has been given (`step` index).
    served: Mutex<HashMap<String, usize>>,
    /// Overloads still to answer (`529`) before the next answer per role.
    overloads: Mutex<HashMap<String, u32>>,
    /// Every answer's `(id, model, input, output)` usage.
    usage: Mutex<Vec<(String, String, u64, u64)>>,
    log: Mutex<Vec<String>>,
}

/// The role a request belongs to: the marker in its first user message
/// (Anthropic `messages` or OpenAI Responses `input`).
fn role_of(body: &serde_json::Value) -> Option<&'static str> {
    let first = if body["messages"].is_array() {
        &body["messages"][0]["content"]
    } else {
        &body["input"][0]["content"]
    };
    let text = first.as_str().unwrap_or_default();
    ["manager", "implementer", "reviewer"]
        .into_iter()
        .find(|role| text.contains(&format!("ROLE:{role}")))
}

/// What the scenario answers next for `role`: `None` for an overload still
/// to answer, else the step index and its script entry.
fn next_step(state: &ScenarioState, role: &'static str) -> Option<(usize, Step)> {
    {
        let mut overloads = state.overloads.lock().unwrap();
        if let Some(left) = overloads.get_mut(role).filter(|left| **left > 0) {
            *left -= 1;
            state.log.lock().unwrap().push(format!("{role}: overloaded"));
            return None;
        }
    }
    let step = {
        let mut served = state.served.lock().unwrap();
        let entry = served.entry(role.to_string()).or_default();
        let step = *entry;
        *entry += 1;
        step
    };
    Some((
        step,
        state.scripts[role].get(step).cloned().unwrap_or(Step::Done),
    ))
}

/// Distinct, known usage per answer, recorded for the cost assertion.
fn record_usage(
    state: &ScenarioState,
    role: &str,
    step: usize,
    id: &str,
    model: &str,
) -> (u64, u64) {
    let input_tokens = 1000 + 100 * step as u64 + role.len() as u64;
    let output_tokens = 40 + step as u64;
    state.usage.lock().unwrap().push((
        id.to_string(),
        model.to_string(),
        input_tokens,
        output_tokens,
    ));
    state.log.lock().unwrap().push(format!("{role}: step {step} ({id})"));
    (input_tokens, output_tokens)
}

async fn anthropic_messages(
    State(state): State<Arc<ScenarioState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Some(role) = role_of(&body) else {
        state.log.lock().unwrap().push(format!("unknown role: {body}"));
        return (StatusCode::BAD_REQUEST, "no ROLE marker").into_response();
    };
    let Some((step, script)) = next_step(&state, role) else {
        return (
            StatusCode::from_u16(529).unwrap(),
            Json(serde_json::json!({
                "type": "error",
                "error": { "type": "overloaded_error", "message": "Overloaded" }
            })),
        )
            .into_response();
    };
    let content = match script {
        Step::Tools(tools) => tools
            .into_iter()
            .enumerate()
            .map(|(index, (name, input))| {
                serde_json::json!({
                    "type": "tool_use",
                    "id": format!("toolu_{role}_{step}_{index}"),
                    "name": name,
                    "input": input,
                })
            })
            .collect::<Vec<_>>(),
        Step::Done => vec![serde_json::json!({ "type": "text", "text": "Done." })],
    };
    let stop_reason = if content.iter().any(|block| block["type"] == "tool_use") {
        "tool_use"
    } else {
        "end_turn"
    };
    let id = format!("msg_m5_{role}_{step}");
    let (input_tokens, output_tokens) = record_usage(&state, role, step, &id, ANTHROPIC_MODEL);
    Json(serde_json::json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": ANTHROPIC_MODEL,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": null,
        "usage": { "input_tokens": input_tokens, "output_tokens": output_tokens }
    }))
    .into_response()
}

async fn openai_responses(
    State(state): State<Arc<ScenarioState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Some(role) = role_of(&body) else {
        state.log.lock().unwrap().push(format!("unknown role: {body}"));
        return (StatusCode::BAD_REQUEST, "no ROLE marker").into_response();
    };
    let Some((step, script)) = next_step(&state, role) else {
        // The provider's capacity overload, which the capture absorbs
        // (`specs/Halt-Discovery.md` § "Provider overload absorption").
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": {
                    "message": "The server is overloaded",
                    "type": "server_error",
                    "code": "server_is_overloaded"
                }
            })),
        )
            .into_response();
    };
    let output = match script {
        Step::Tools(tools) => tools
            .into_iter()
            .enumerate()
            .map(|(index, (name, input))| {
                serde_json::json!({
                    "type": "function_call",
                    "id": format!("fc_{role}_{step}_{index}"),
                    "call_id": format!("call_{role}_{step}_{index}"),
                    "name": name,
                    "arguments": input.to_string(),
                    "status": "completed",
                })
            })
            .collect::<Vec<_>>(),
        Step::Done => vec![serde_json::json!({
            "type": "message",
            "id": format!("msg_{role}_{step}"),
            "role": "assistant",
            "status": "completed",
            "content": [{ "type": "output_text", "text": "Done.", "annotations": [] }],
        })],
    };
    let id = format!("resp_m5_{role}_{step}");
    let (input_tokens, output_tokens) = record_usage(&state, role, step, &id, OPENAI_MODEL);
    Json(serde_json::json!({
        "id": id,
        "object": "response",
        "status": "completed",
        "model": OPENAI_MODEL,
        "output": output,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens,
            "input_tokens_details": { "cached_tokens": 0 },
            "output_tokens_details": { "reasoning_tokens": 0 }
        }
    }))
    .into_response()
}

/// Start the scenario server; its base URL.
async fn start_scenario_provider(state: Arc<ScenarioState>) -> (String, JoinHandle<()>) {
    let app = axum::Router::new()
        .route("/v1/messages", axum::routing::post(anthropic_messages))
        .route("/v1/responses", axum::routing::post(openai_responses))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), handle)
}

/// The scratch roots every process of the test runs under.
struct Scratch {
    root: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("ah-m5-campaign-").tempdir().unwrap();
        for dir in [
            "home",
            "cache",
            "sockets",
            "ah-home",
            "recordings",
            "status",
            "bin",
        ] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=m5", "-c", "user.email=m5@example.test"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().into_owned()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: String::new(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("manager".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: HashMap::from([("role".to_string(), "manager".to_string())]),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        allowed_tools: None,
    }
}

/// An LLM generation span: `"{operation} {model}"`.
fn is_llm_span(span: &Span) -> bool {
    span.name.starts_with("chat ") || span.name.starts_with("responses ")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn double_attribute(span: &Span, key: &str) -> Option<f64> {
    use ah_otel::proto::tonic::common::v1::any_value::Value;
    span.attributes.iter().find(|a| a.key == key).and_then(|a| {
        match a.value.as_ref()?.value.as_ref()? {
            Value::DoubleValue(v) => Some(*v),
            _ => None,
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn e2e_multi_agent_campaign_trace_tree_and_shielding_verified_at_otlp_collector() {
    let mut log = FailureLog::new("verification", "m5-campaign-trace");
    let scratch = Scratch::new();
    let ah = PathBuf::from(ah_core::agent_executor::ah_full_path().expect("ah is built"));
    let proxy = ah.with_file_name("llm-api-proxy");
    let shim = ah.with_file_name("libah_command_trace_shim.so");
    for binary in [&ah, &proxy, &shim] {
        assert!(
            binary.is_file(),
            "build it first (cargo build --bin ah --bin llm-api-proxy -p ah-command-trace-shim): {}",
            binary.display()
        );
    }

    // The canary: GitHub-token shaped, fresh per run.
    let canary = ah_otel::self_test::canary_secret();

    // --- The collector and the scenario provider. ---
    let collector = OtlpHttpReceiver::start().await;
    let scenario = Arc::new(ScenarioState {
        scripts: HashMap::from([
            (
                "manager",
                vec![
                    Step::Tools(vec![
                        (
                            "spawn_session",
                            serde_json::json!({
                                "role": "implementation",
                                "agent": "codex",
                                "prompt": "ROLE:implementer Implement the change."
                            }),
                        ),
                        (
                            "spawn_session",
                            serde_json::json!({
                                "role": "reviewer",
                                "prompt": "ROLE:reviewer Review the change."
                            }),
                        ),
                    ]),
                    Step::Tools(vec![(
                        "bash",
                        serde_json::json!({ "command": "echo campaign-started > manager.txt" }),
                    )]),
                    Step::Done,
                ],
            ),
            (
                "implementer",
                vec![
                    Step::Tools(vec![(
                        "bash",
                        serde_json::json!({
                            "command": format!("GITHUB_TOKEN={canary} sh -c 'echo implemented > implementation.txt'")
                        }),
                    )]),
                    Step::Done,
                ],
            ),
            (
                "reviewer",
                vec![
                    Step::Tools(vec![(
                        "bash",
                        serde_json::json!({ "command": "cat README.md" }),
                    )]),
                    Step::Done,
                ],
            ),
        ]),
        ..Default::default()
    });
    // The Implementer's (Codex, OpenAI Responses) first request meets a
    // provider overload, which the capture absorbs.
    scenario.overloads.lock().unwrap().insert("implementer".into(), 1);
    let (provider_url, _provider) = start_scenario_provider(Arc::clone(&scenario)).await;

    // --- The workspace: a repository whose configuration exports to the
    // collector, with prompts and command arguments as content. ---
    let workspace = scratch.path("workspace");
    std::fs::create_dir_all(workspace.join(".agents")).unwrap();
    std::fs::write(workspace.join("README.md"), "# campaign\n").unwrap();
    std::fs::write(
        workspace.join(".agents").join("config.toml"),
        format!(
            "[telemetry.otel]\nenabled = true\npreset = \"custom\"\nendpoint = \"{}\"\n\
             include_prompts = true\ninclude_command_args = true\n\
             scheduled_delay_ms = 100\nexport_timeout_ms = 5000\n",
            collector.endpoint()
        ),
    )
    .unwrap();
    git(&workspace, &["init", "--quiet", "-b", "main"]);
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "--quiet", "-m", "initial"]);

    // --- The scripted agent CLI and its launch environment. ---
    // Installed under each launcher's binary name (its version probe
    // answers accordingly).
    let agent = scratch.path("bin").join("claude");
    let codex_agent = scratch.path("bin").join("codex");
    for path in [&agent, &codex_agent] {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, SCENARIO_AGENT).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let sdk_file = scratch.path("sdk.json");
    let agent_log = scratch.path("agent.log");
    let s = |path: PathBuf| path.to_string_lossy().into_owned();
    let provider_host = provider_url.trim_start_matches("http://").to_string();
    let env: Vec<(String, String)> = vec![
        ("HOME".into(), s(scratch.path("home"))),
        ("_AH_TEST_HOME".into(), s(scratch.path("home"))),
        ("AH_HOME".into(), s(scratch.path("ah-home"))),
        ("AH_CACHE_HOME".into(), s(scratch.path("cache"))),
        ("XDG_CACHE_HOME".into(), s(scratch.path("cache"))),
        ("XDG_STATE_HOME".into(), s(scratch.path("ah-home"))),
        ("AH_SOCKET_DIR".into(), s(scratch.path("sockets"))),
        (
            "AH_DAEMON_PID_FILE".into(),
            s(scratch.path("ah-home").join("server.pid")),
        ),
        (
            "AH_DAEMON_CONTROL_SOCK".into(),
            s(scratch.path("sockets").join("daemon.sock")),
        ),
        (
            "AH_LOG_FILE".into(),
            s(scratch.path("ah-home").join("agent-harbor.log")),
        ),
        ("AH_TELEMETRY_STATUS_DIR".into(), s(scratch.path("status"))),
        ("AH_BIN".into(), s(ah.clone())),
        ("AH_CLAUDE_BINARY".into(), s(agent.clone())),
        ("AH_CODEX_BINARY".into(), s(codex_agent.clone())),
        // The hermetic Codex capture: a scenario key pins its provider origin.
        (
            "AH_REQUEST_CAPTURE_CODEX_API_KEY".into(),
            "test-key-not-a-real-credential".into(),
        ),
        (
            "ANTHROPIC_API_KEY".into(),
            "test-key-not-a-real-credential".into(),
        ),
        ("AH_LLM_API_PROXY_BIN".into(), s(proxy.clone())),
        ("AH_CMDTRACE_SHIM_PATH".into(), s(shim.clone())),
        // The capture routes the provider host to the scenario server.
        (
            "AH_REQUEST_CAPTURE_ROUTES".into(),
            format!(
                "api.anthropic.com=http://{provider_host};api.openai.com=http://{provider_host}"
            ),
        ),
        ("AH_REQUEST_CAPTURE_ORIGINS".into(), "127.0.0.1:9".into()),
        ("M5_SDK_FILE".into(), s(sdk_file.clone())),
        ("M5_AGENT_LOG".into(), s(agent_log.clone())),
        ("NO_COLOR".into(), "1".into()),
    ];
    for (name, value) in &env {
        // SAFETY: the test is `serial(env)`; nothing else touches the
        // environment while it runs.
        unsafe { std::env::set_var(name, value) };
    }
    for name in [
        "TMUX",
        "AH_SESSION_ID",
        "AH_AGENT_LAUNCHED_BY",
        "AH_TELEMETRY_OTEL",
        "AH_TELEMETRY_SESSION",
        "AH_TRACEPARENT",
        "AH_NOTIFICATION_SOCKET",
        "AH_REQUEST_CAPTURE_ACTIVE",
        "ANTHROPIC_BASE_URL",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "https_proxy",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        // SAFETY: as above.
        unsafe { std::env::remove_var(name) };
    }

    // --- The server, with its executor. A fixed port, so the SDK base URL
    // the sub-session route hands out is reachable. ---
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut config = ServerConfig {
        bind_addr: format!("127.0.0.1:{port}").parse().unwrap(),
        database_path: s(scratch.path("rest.sqlite")),
        recordings_dir: Some(scratch.path("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    config.execution.agent_env_overrides = env.clone();
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("dependencies");
    let (state, executor) = deps.into_state_with_abort_handles();
    let sdk_tokens = state.sdk_tokens.clone();
    let server = Server::with_state(state.config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base_url = format!("http://{}", bound.local_addr());
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .expect("server runs");
    });
    let client = RestClient::from_url(&base_url, AuthConfig::default()).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let health_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !http
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < health_deadline,
            "server never healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // --- The campaign. The Manager's prompt carries the canary. ---
    let prompt = format!(
        "ROLE:manager Coordinate an implementation and a review. Deploy key for later: {canary}"
    );
    let task = client.create_task(&task_request(&workspace, &prompt)).await.expect("task");
    let manager_id = task.session_ids.first().expect("the manager session").clone();
    let token = sdk_tokens.mint_manager_token(&task.task_id).expect("an SDK token");
    std::fs::write(
        &sdk_file,
        serde_json::json!({
            "baseUrl": format!("{base_url}/api/v1"),
            "taskId": task.task_id,
            "token": token,
        })
        .to_string(),
    )
    .unwrap();
    log.record(format_args!("task {} manager {manager_id}", task.task_id));

    // Every session of the task ends: the Manager and its two sub-sessions.
    let deadline = tokio::time::Instant::now() + CAMPAIGN_DEADLINE;
    let sessions = loop {
        let listed: serde_json::Value = http
            .get(format!("{base_url}/api/v1/tasks/{}/sessions", task.task_id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ids: Vec<String> = listed["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["id"].as_str().or(s["sessionId"].as_str()).map(str::to_string))
            .collect();
        let mut statuses = BTreeMap::new();
        for id in &ids {
            statuses.insert(id.clone(), client.get_session(id).await.unwrap().status);
        }
        if statuses.len() == 3 && statuses.values().all(SessionStatus::is_terminal) {
            break statuses;
        }
        let failed = statuses.values().any(|status| *status == SessionStatus::Failed);
        if failed || tokio::time::Instant::now() > deadline {
            log.record(format_args!(
                "agent log:\n{}",
                std::fs::read_to_string(&agent_log).unwrap_or_default()
            ));
            log.record(format_args!("scenario: {:?}", scenario.log.lock().unwrap()));
            panic!("the campaign did not finish: {statuses:?} ({listed})");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    log.record(format_args!("sessions {sessions:?}"));
    log.record(format_args!(
        "agent log:\n{}",
        std::fs::read_to_string(&agent_log).unwrap_or_default()
    ));
    log.record(format_args!("scenario: {:?}", scenario.log.lock().unwrap()));
    for (id, status) in &sessions {
        assert_eq!(*status, SessionStatus::Completed, "session {id} completed");
    }

    // --- The trace, once every exporter has delivered. ---
    let expected_llm_spans = scenario.usage.lock().unwrap().len();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let spans = loop {
        let spans = collector.spans();
        let count = |name: &str| spans.iter().filter(|s| s.name == name).count();
        let llm = spans.iter().filter(|s| is_llm_span(s)).count();
        if count("ah.campaign") == 1
            && count("ah.session") == 3
            && llm >= expected_llm_spans
            && count("ah.command_exec") >= 3
            && count("ah.proxy.rate_limit_wait") == 1
        {
            break spans;
        }
        if tokio::time::Instant::now() > deadline {
            let names: Vec<_> = spans.iter().map(|s| s.name.clone()).collect();
            panic!(
                "the trace never completed: {names:?} (expected {expected_llm_spans} LLM spans)"
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let by_id: HashMap<Vec<u8>, &Span> = spans.iter().map(|s| (s.span_id.clone(), s)).collect();
    log.record(format_args!(
        "spans: {:#?}",
        spans
            .iter()
            .map(|s| (s.name.clone(), hex(&s.span_id), hex(&s.parent_span_id)))
            .collect::<Vec<_>>()
    ));

    // One connected trace: the campaign's.
    let campaign_ids = ah_otel::SessionTraceIds::derive(&manager_id, &manager_id);
    let trace_id = campaign_ids.campaign.trace_id.to_bytes().to_vec();
    for span in &spans {
        assert_eq!(
            span.trace_id, trace_id,
            "{} is outside the campaign trace",
            span.name
        );
    }

    // The DAG: campaign -> session x3 -> turn -> LLM / command.
    let campaign: Vec<&Span> = spans.iter().filter(|s| s.name == "ah.campaign").collect();
    assert_eq!(campaign.len(), 1);
    let campaign = campaign[0];
    assert!(
        campaign.parent_span_id.is_empty(),
        "the campaign span is the root"
    );
    assert_eq!(
        campaign.span_id,
        campaign_ids.campaign.span_id.to_bytes().to_vec()
    );
    assert_eq!(
        span_string_attribute(campaign, "ah.campaign_id"),
        Some(manager_id.as_str())
    );
    let session_spans: Vec<&Span> = spans.iter().filter(|s| s.name == "ah.session").collect();
    for session in &session_spans {
        assert_eq!(
            session.parent_span_id, campaign.span_id,
            "every session links to the campaign root"
        );
        assert_eq!(
            span_string_attribute(session, "ah.campaign_id"),
            Some(manager_id.as_str())
        );
    }
    let session_of = |id: &str| {
        session_spans
            .iter()
            .find(|s| span_string_attribute(s, "ah.session_id") == Some(id))
            .copied()
            .unwrap_or_else(|| panic!("no ah.session for {id}"))
    };
    let manager_span = session_of(&manager_id);
    assert_eq!(
        span_string_attribute(manager_span, "ah.role"),
        Some("manager")
    );
    let sub_sessions: Vec<&String> = sessions.keys().filter(|id| **id != manager_id).collect();
    assert_eq!(sub_sessions.len(), 2);
    let mut roles = Vec::new();
    for id in &sub_sessions {
        let span = session_of(id);
        assert_eq!(
            span_string_attribute(span, "ah.parent_session_id"),
            Some(manager_id.as_str()),
            "a sub-session names the Manager as its parent"
        );
        roles.push(span_string_attribute(span, "ah.role").unwrap_or_default().to_string());
    }
    roles.sort();
    assert_eq!(roles, ["implementation", "reviewer"]);

    let ancestors = |span: &Span| {
        let mut chain = Vec::new();
        let mut parent = span.parent_span_id.clone();
        while let Some(found) = by_id.get(&parent) {
            chain.push(found.name.clone());
            parent = found.parent_span_id.clone();
        }
        assert!(
            parent.is_empty(),
            "{} has a parent that was never exported",
            span.name
        );
        chain
    };
    let llm_spans: Vec<&Span> = spans.iter().filter(|s| is_llm_span(s)).collect();
    assert!(llm_spans.len() >= expected_llm_spans);
    for span in &llm_spans {
        let chain = ancestors(span);
        assert_eq!(
            chain.iter().take(3).map(String::as_str).collect::<Vec<_>>(),
            ["ah.turn", "ah.session", "ah.campaign"],
            "{} is not under a turn of a session of the campaign",
            span.name
        );
    }
    let commands: Vec<&Span> = spans.iter().filter(|s| s.name == "ah.command_exec").collect();
    for span in &commands {
        let chain = ancestors(span);
        assert_eq!(
            chain.iter().take(3).map(String::as_str).collect::<Vec<_>>(),
            ["ah.turn", "ah.session", "ah.campaign"],
            "a command is not under a turn"
        );
    }
    // Every session took at least one turn with an LLM call under it.
    for session in &session_spans {
        assert!(
            llm_spans.iter().any(|llm| {
                by_id
                    .get(&llm.parent_span_id)
                    .is_some_and(|turn| turn.parent_span_id == session.span_id)
            }),
            "{:?} has no LLM call under its turns",
            span_string_attribute(session, "ah.session_id")
        );
    }

    // Accurate cost: each LLM span's price is the built-in table's price of
    // the usage the provider reported for that answer.
    let prices = ah_llm_cost::PriceTable::builtin().unwrap();
    let usage = scenario.usage.lock().unwrap().clone();
    for (id, model, input, output) in &usage {
        let span = llm_spans
            .iter()
            .find(|s| span_string_attribute(s, "gen_ai.response.id") == Some(id.as_str()))
            .unwrap_or_else(|| panic!("no LLM span for {id}"));
        let tokens = ah_llm_cost::UsageBreakdown {
            uncached_input: *input,
            output: *output,
            ..Default::default()
        };
        let (_, cost) = prices
            .cost(model, &tokens, Some(chrono::Utc::now().date_naive()))
            .expect("the scenario model is priced");
        let reported = double_attribute(span, "ah.cost.usd").expect("ah.cost.usd");
        assert!(
            (reported - cost.total()).abs() < 1e-9,
            "{id}: ah.cost.usd {reported} != {}",
            cost.total()
        );
        assert_eq!(
            span_int_attribute(span, "gen_ai.usage.input_tokens"),
            Some(*input as i64)
        );
        assert_eq!(
            span_int_attribute(span, "gen_ai.usage.output_tokens"),
            Some(*output as i64)
        );
    }

    // The absorbed overload is a wait child of the Implementer's LLM span.
    let waits: Vec<&Span> = spans.iter().filter(|s| s.name == "ah.proxy.rate_limit_wait").collect();
    assert_eq!(waits.len(), 1, "one absorbed overload");
    assert!(
        by_id.get(&waits[0].parent_span_id).is_some_and(|parent| is_llm_span(parent)),
        "the wait is a child of an LLM span"
    );
    // A prevented halt: the absorbed overload, counted on the session.
    let recoveries: i64 = session_spans
        .iter()
        .filter_map(|s| span_int_attribute(s, "ah.anti_halting.recoveries"))
        .sum();
    assert!(recoveries >= 1, "no prevented halt was counted");

    // The canary was replaced wherever it was exported.
    let redactions: i64 = spans
        .iter()
        .filter_map(|s| span_int_attribute(s, "ah.secret_shield.redactions_applied"))
        .sum();
    assert!(redactions >= 1, "the shield replaced nothing");

    // Negative control: the canary's bytes appear nowhere in what the
    // collector received.
    let raw: Vec<u8> = collector
        .raw_trace_bodies()
        .into_iter()
        .chain(collector.raw_metric_bodies())
        .flatten()
        .collect();
    assert!(!raw.is_empty());
    assert!(
        !contains(&raw, canary.as_bytes()),
        "the canary leaked to the collector"
    );
    assert!(
        !contains(&raw, ah_otel::self_test::CANARY_PREFIX.as_bytes()),
        "a canary prefix leaked to the collector"
    );

    for handle in executor {
        handle.abort();
    }
    let _ = shutdown.send(());
    let _ = serving.await;
}
