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
//! - The Manager's agent runs a shell command that spawns an Implementer
//!   (Codex) and a Reviewer (no agent named, so the task's own: Claude Code)
//!   through `spawnSession` (`POST /api/v1/tasks/{id}/sub-sessions` with the
//!   task's SDK token, naming the Manager as the parent); the executor
//!   launches each the same way, deriving its `AH_TRACEPARENT` from the
//!   campaign root.
//! - Each session's `[telemetry.otel]` table comes from the executor's
//!   layered resolution (`AH_TELEMETRY_OTEL`): the collector and content
//!   switches from the user's file (a trusted layer, OpenTelemetry M6), and
//!   `enabled` from the workspace's `.agents/config.toml`; the recorders, the MITM proxies and the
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
//! Not asserted, and why. Each of the three was dropped from the milestone's
//! deliverable and verification by operator decision on 2026-11-12 (relayed by
//! fm-mgr), and each is kept by an open issue that names the check its fix must
//! add to this test:
//!
//! - **`ah.active_proxy.transaction`.** The plan's trace includes the Active
//!   Proxy's tool-repair transaction spans, but `llm-api-proxy` does not run
//!   the Active Proxy yet: that integration is Active-Proxy milestone M5
//!   (`milestones/Active-Proxy.milestones.org`, planned), and
//!   `llm-api-proxy` does not depend on `ah-active-proxy`. Synthesising the
//!   span here, or calling `ah-active-proxy` from the test, would verify the
//!   test, not the product. The assertion to add when Active-Proxy M5 lands is
//!   in `issues/2026-11-14-no-production-trace-carries-an-active-proxy-transaction-span.org`.
//! - **The commands' CoW snapshot ids.** The passthrough recorder spans the
//!   agent's own commands (fixed in 06e0339e7; before that it spanned the
//!   `ah <agent>` launcher's children). Every session here runs `in_place`,
//!   though, launched with `--fs-snapshots disable`, so no command span carries
//!   `ah.snapshot.pre_id` / `post_id`. The test asserts that every command span
//!   sits under a turn of a session of the campaign, and checks no snapshot
//!   attribute. The check a CoW session must add is in
//!   `issues/2026-11-14-no-test-shows-a-rest-sessions-command-spans-carry-snapshot-ids.org`.
//! - **`ah.proxy.credential_wait`.** Credential rotation exists only in the
//!   base-URL proxy (`proxy.rs`), and no REST launch routes a session's
//!   traffic through it with the session's trace context; the transparent
//!   MITM every REST session uses never rotates credentials
//!   (`issues/2026-11-10-credential-rotation-never-reaches-a-rest-sessions-trace.org`,
//!   which names the `ah.proxy.credential_wait` check its fix adds here).
//!   The prevented halt this campaign exercises is the MITM's absorption of a
//!   provider overload (`ProxyRateLimitAbsorbed`, an `ah.proxy.rate_limit_wait`
//!   child span), which is the transparent path's recovery.
//!
//! The agents are the real agent CLIs of the development shell: `claude`
//! (Claude Code) for the Manager and the Reviewer and `codex` (the OpenAI
//! Codex CLI, whose Responses dialect carries the absorbed overload) for the
//! Implementer, resolved from `PATH` (the Nix dev shell pins both) and handed
//! to the `ah claude` / `ah codex` launchers as `AH_CLAUDE_BINARY` /
//! `AH_CODEX_BINARY`. They run with placeholder API keys and reach no
//! network: the capture routes `api.anthropic.com` and `api.openai.com` to the
//! local scenario servers and every other host the CLIs know
//! (`BLACKHOLED_HOSTS`) to a closed loopback port, every other
//! proxy-honouring connection goes to that port too (`HTTPS_PROXY` and
//! friends, loopback exempt), and Claude Code's non-essential traffic,
//! auto-updater, telemetry and error reporting and Codex's update check and
//! analytics are switched off. One residual: the capture's own MITM proxy,
//! which the Codex launch routes all of Codex's traffic through, tunnels a
//! host it has no route for, so a host outside that list would be reached.
//!
//! What each agent does is the scenario's: the provider answers name the
//! tool calls, and the agent runs them with its own shell tool. The Manager
//! spawns its two sub-sessions the only way a REST-launched agent can, a
//! shell command calling the TaskOrchestrationSDK's
//! `POST /api/v1/tasks/{id}/sub-sessions` with an `AhSdkToken` credential.
//! A plain REST agent session is launched with no SDK token
//! (`specs/Task-Orchestration-SDK.md` § "Authentication and scope": a bearer
//! in an LLM agent's environment is ambient authority); the product hands
//! `AH_SDK_TOKEN` / `AH_SDK_BASE_URL` / `AH_TASK_ID` only to the task
//! executor's manager harness and loop driver
//! (`handlers::tasks::executor_launch_sdk_environment`), which do not run the
//! Manager as an `ah agent record` session. So the test mints the Manager's
//! token with the function those launches use
//! (`sdk_auth::manager_sdk_environment_for_session_launch`) once the task
//! exists, and delivers that environment in a file the scripted command
//! sources (`sdk.env` in the scratch root, named in the command itself: the
//! sandbox carries no test variable into the session), all but its
//! `AH_SDK_BASE_URL`: the Manager runs in
//! the local sandbox, which reaches the REST server only as the daemon's
//! session listener and names that to the session as its `AH_SDK_BASE_URL`
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7, "Necessary
//! services"). The call itself is the production route, authenticated with
//! the session's SDK token.
//!
//! Mocks, and why (the only two the plan allows):
//!
//! - **The provider-shaped LLM scenario servers**: two `llm-api-proxy
//!   test-server` processes, one per agent dialect (Claude Code's Anthropic
//!   Messages, Codex's OpenAI Responses), playing the scenarios this test
//!   writes (`scenario_files`): a script per role, routed by the `ROLE:`
//!   marker of its prompt, with a distinct, known usage per answer, one
//!   `server_is_overloaded` 503 for the capture to absorb, and the canary in a
//!   scripted command. Hermetic tests never reach a real provider
//!   (`specs/LLM-Request-Capture.md`), and the asserted cost needs known usage.
//! - **The in-process OTLP collector** (`ah_otel::test_support::OtlpHttpReceiver`):
//!   the assertions are about what a collector receives.
//!
//! Everything else is real: the server, its executor and sub-session path,
//! `ah`, the recorders, the transparent capture with its MITM and shim, the
//! agent CLIs, the exporters and the shields.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, model_defaults};
use ah_otel::proto::tonic::trace::v1::Span;
use ah_otel::test_support::{OtlpHttpReceiver, span_int_attribute, span_string_attribute};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// How long the whole campaign may take.
const CAMPAIGN_DEADLINE: Duration = Duration::from_secs(420);

/// How long a scenario server may take to announce its port and answer
/// its health check.
const SCENARIO_SERVER_STARTUP: Duration = Duration::from_secs(30);

/// The placeholder key every agent is launched with: the scenario servers
/// accept any key, and no real account exists. Not `test-key-<role>`
/// shaped, because the scenario server reads such a key as the request's
/// role, and the roles here are routed by their prompts.
const PLACEHOLDER_KEY: &str = "placeholder-key-not-a-real-credential";

/// A closed loopback port. Every proxy-honouring connection that is not to
/// loopback is sent here, so nothing the agents attempt reaches the network.
const EGRESS_BLACKHOLE: &str = "http://127.0.0.1:9";

/// Hosts the agent CLIs know besides their providers' API hosts (Claude
/// Code's and Codex's account, telemetry, plugin and update endpoints). The
/// local capture tunnels a `CONNECT` to a host it has no route for, so each
/// of these is routed to [`EGRESS_BLACKHOLE`] instead: an attempt fails
/// locally rather than reaching the network.
const BLACKHOLED_HOSTS: &[&str] = &[
    "statsig.anthropic.com",
    "console.anthropic.com",
    "claude.ai",
    "chatgpt.com",
    "ab.chatgpt.com",
    "auth.openai.com",
    "files.openai.com",
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "agent-plugins.org",
];

/// One answer of the scenario: optionally a shell command for the agent to
/// run with its own tool, and the usage the provider reports for it.
struct Answer {
    command: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
}

impl Answer {
    fn tool(command: impl Into<String>, input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            command: Some(command.into()),
            input_tokens,
            output_tokens,
        }
    }

    fn done(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            command: None,
            input_tokens,
            output_tokens,
        }
    }
}

/// One role's script: the marker its prompts carry and its answers, in order.
struct RoleScript {
    role: &'static str,
    /// The provider model the scenario server answers as (it names its
    /// dialect's default model in every response).
    model: &'static str,
    /// Answer the first request with a provider overload (`503
    /// server_is_overloaded`) before the first scripted answer.
    overload_first: bool,
    answers: Vec<Answer>,
}

impl RoleScript {
    fn marker(&self) -> String {
        format!("ROLE:{}", self.role)
    }
}

/// The scenario of `scripts` (all of one dialect) as the `llm-api-proxy
/// test-server` scenario document (`specs/Scenario-Format.md`): one role per
/// script, matched by its marker and by the absence of every other role's,
/// each answer an `llmResponse` with its usage, followed by the `runCmd` the
/// agent maps to its own shell tool.
fn scenario_document(name: &str, scripts: &[&RoleScript]) -> serde_json::Value {
    let mut roles = serde_json::Map::new();
    let mut timeline = Vec::new();
    for script in scripts {
        let others: Vec<String> = scripts
            .iter()
            .filter(|other| other.role != script.role)
            .map(|other| other.marker())
            .collect();
        let mut matcher = serde_json::json!({ "promptContains": script.marker() });
        if !others.is_empty() {
            matcher["promptExcludes"] = serde_json::json!(others);
        }
        roles.insert(script.role.to_string(), matcher);
        timeline.push(serde_json::json!({
            "role": script.role,
            "userInputs": [{ "relativeTime": 0, "input": script.marker() }],
        }));
        if script.overload_first {
            // The provider's capacity overload, which the capture absorbs
            // (`specs/Halt-Discovery.md` § "Provider overload absorption").
            timeline.push(serde_json::json!({
                "role": script.role,
                "llmResponse": [{ "error": {
                    "errorType": "server_error",
                    "code": "server_is_overloaded",
                    "statusCode": 503,
                    "message": "Selected model is at capacity. Please try a different model.",
                }}],
            }));
        }
        for (step, answer) in script.answers.iter().enumerate() {
            let text = if answer.command.is_some() {
                format!("Step {step}: running a command.")
            } else {
                "Done.".to_string()
            };
            timeline.push(serde_json::json!({
                "role": script.role,
                "llmResponse": [
                    { "assistant": [{ "relativeTime": 0, "content": text }] },
                    { "usage": {
                        "inputTokens": answer.input_tokens,
                        "outputTokens": answer.output_tokens,
                    }},
                ],
            }));
            if let Some(command) = &answer.command {
                timeline.push(serde_json::json!({
                    "role": script.role,
                    "agentToolUse": {
                        "toolName": "runCmd",
                        "toolCallId": format!("m5-{}-{step}", script.role),
                        "args": { "command": command, "description": "Run the scripted command" },
                        "result": "ok",
                        "status": "ok",
                    },
                }));
            }
        }
    }
    serde_json::json!({
        "name": name,
        "server": { "mode": "mock", "roles": roles },
        "timeline": timeline,
    })
}

/// The version an agent CLI reports (`2.1.300 (Claude Code)`,
/// `codex-cli 0.154.0`): the first dotted-number token. The scenario server
/// picks the agent's tool schema by it.
fn agent_version(binary: &Path) -> String {
    let output = std::process::Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .reliable_output()
        .unwrap_or_else(|error| panic!("{} --version: {error}", binary.display()));
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .find(|token| token.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or_else(|| panic!("{} --version printed no version: {text}", binary.display()))
        .to_string()
}

/// The real agent CLI `name` from the development shell's `PATH`.
fn dev_shell_agent(name: &str) -> PathBuf {
    which::which(name).unwrap_or_else(|error| {
        panic!("the real `{name}` CLI is required (run inside `nix develop`): {error}")
    })
}

/// A running `llm-api-proxy test-server`: its base URL, and the process,
/// killed when the handle drops.
struct ScenarioServer {
    url: String,
    request_log: PathBuf,
    _child: tokio::process::Child,
}

/// The line `llm-api-proxy test-server` prints once it is bound.
const PORT_ANNOUNCEMENT: &str = "[llm-api-proxy] Server listening on port ";

/// Start `llm-api-proxy test-server` on an ephemeral loopback port, playing
/// `scenario` for `agent_type` at `version`; its output goes to
/// `dir/{label}.log`, its request/response log to `dir/{label}-requests.jsonl`.
async fn start_scenario_server(
    proxy: &Path,
    dir: &Path,
    label: &str,
    scenario: &Path,
    agent_type: &str,
    version: &str,
) -> ScenarioServer {
    let request_log = dir.join(format!("{label}-requests.jsonl"));
    let mut child = tokio::process::Command::new(proxy)
        .args(["test-server", "--port", "0", "--host", "127.0.0.1"])
        .arg("--scenario-file")
        .arg(scenario)
        .args(["--agent-type", agent_type, "--agent-version", version])
        .arg("--scenario-define")
        .arg(format!("workspace_root={}", dir.display()))
        .arg("--request-log")
        .arg(&request_log)
        .args(["--log-body", "--log-responses"])
        .env(
            "LLM_API_PROXY_AGENT_REQUESTS_DIR",
            dir.join(format!("{label}-agent-requests")),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn llm-api-proxy test-server");
    let mut process_log = tokio::fs::File::create(dir.join(format!("{label}.log"))).await.unwrap();
    let mut stderr_log =
        tokio::fs::File::create(dir.join(format!("{label}.stderr.log"))).await.unwrap();
    let mut stderr = child.stderr.take().unwrap();
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stderr, &mut stderr_log).await;
    });
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let port = tokio::time::timeout(SCENARIO_SERVER_STARTUP, async {
        while let Some(line) = stdout.next_line().await.unwrap() {
            process_log.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            if let Some(port) = line.strip_prefix(PORT_ANNOUNCEMENT) {
                return port.trim().parse::<u16>().expect("an announced port");
            }
        }
        panic!("{label}: the scenario server exited before announcing its port");
    })
    .await
    .unwrap_or_else(|_| panic!("{label}: the scenario server never announced its port"));
    tokio::spawn(async move {
        while let Ok(Some(line)) = stdout.next_line().await {
            let _ = process_log.write_all(format!("{line}\n").as_bytes()).await;
        }
    });
    let url = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let deadline = tokio::time::Instant::now() + SCENARIO_SERVER_STARTUP;
    while !http
        .get(format!("{url}/health"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{label}: the scenario server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    ScenarioServer {
        url,
        request_log,
        _child: child,
    }
}

/// Stands for the SDK environment file's path in [`SPAWN_SUB_SESSIONS`].
const SDK_ENV_PLACEHOLDER: &str = "@SDK_ENV@";

/// The Manager's first command: spawn the Implementer (Codex) and the
/// Reviewer through the TaskOrchestrationSDK, with the SDK environment of a
/// manager launch (`AH_SDK_TOKEN` and `AH_TASK_ID` from the file
/// [`SDK_ENV_PLACEHOLDER`] stands for, see the module documentation;
/// `AH_SDK_BASE_URL` from the sandbox, which gives the session its REST
/// server as the session listener), naming the Manager
/// (`$AH_SESSION_ID`) as the parent. The role markers are assembled at run
/// time, so neither sub-session's marker ever appears in the Manager's own
/// conversation. It prints only the spawned session ids.
const SPAWN_SUB_SESSIONS: &str = r#"for i in $(seq 600); do [ -s "@SDK_ENV@" ] && break; sleep 0.1; done
. "@SDK_ENV@"
python3 - <<'PY'
import json, os, urllib.request
base, token, task = os.environ["AH_SDK_BASE_URL"], os.environ["AH_SDK_TOKEN"], os.environ["AH_TASK_ID"]
local = urllib.request.build_opener(urllib.request.ProxyHandler({}))
for role, agent, marker, prompt in (
    ("implementation", "codex", "implementer", "Implement the change."),
    ("reviewer", None, "reviewer", "Review the change."),
):
    body = {"role": role, "prompt": "ROLE" + ":" + marker + " " + prompt,
            "parentSessionIds": [os.environ["AH_SESSION_ID"]], "workingCopy": "in-place"}
    if agent:
        body["agent"] = agent
    request = urllib.request.Request(
        base.rstrip("/") + "/tasks/" + task + "/sub-sessions",
        data=json.dumps(body).encode(), method="POST",
        headers={"content-type": "application/json", "authorization": "AhSdkToken " + token})
    with local.open(request, timeout=60) as response:
        created = json.load(response)
    print(role, created.get("sessionId") or created.get("id"))
PY"#;

/// The scratch roots every process of the test runs under. Kept (and named
/// on stderr) when the test fails, for the agents' homes, the scenario
/// servers' request logs and the recordings.
struct Scratch {
    root: Option<tempfile::TempDir>,
}

impl Scratch {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("ah-m5-campaign-").tempdir().unwrap();
        for dir in [
            "home/.config",
            "home/.local/share",
            "home/.codex",
            "cache",
            "sockets",
            "ah-home",
            "recordings",
            "status",
            "scenarios",
        ] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        Self { root: Some(root) }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.as_ref().expect("the scratch root").path().join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Some(root) = self.root.take() {
                let kept = root.keep();
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test scratch kept: {}",
                    kept.display()
                );
            }
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=m5", "-c", "user.email=m5@example.test"])
        .args(args)
        .current_dir(dir)
        .reliable_output()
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
        extensions: None,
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
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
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

/// Where `needle` occurs in what the collector received, for a failure
/// message: each span attribute or event attribute holding it (span name,
/// component, key), and each metrics request holding it.
fn leak_locations(collector: &OtlpHttpReceiver, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    for span in collector.spans() {
        for attribute in &span.attributes {
            if format!("{:?}", attribute.value).contains(needle) {
                found.push(format!("span {} attribute {}", span.name, attribute.key));
            }
        }
        for event in &span.events {
            for attribute in &event.attributes {
                if format!("{:?}", attribute.value).contains(needle) {
                    found.push(format!(
                        "span {} event {} attribute {}",
                        span.name, event.name, attribute.key
                    ));
                }
            }
        }
    }
    for span in collector.spans() {
        if format!("{span:?}").contains(needle)
            && !found.iter().any(|f| f.starts_with(&format!("span {} ", span.name)))
        {
            found.push(format!(
                "span {} (outside its attributes and events)",
                span.name
            ));
        }
    }
    for (index, request) in collector.metrics_requests().iter().enumerate() {
        if format!("{request:?}").contains(needle) {
            found.push(format!("metrics request {index}"));
        }
    }
    for (index, body) in collector.raw_trace_bodies().iter().enumerate() {
        if contains(body, needle.as_bytes()) {
            found.push(format!("trace request {index} ({} bytes)", body.len()));
        }
    }
    found
}

/// Copy each scenario server's request/response log into the test log.
fn record_scenario_logs(log: &mut FailureLog, servers: &[&ScenarioServer]) {
    for server in servers {
        log.record(format_args!(
            "scenario server {} ({}):\n{}",
            server.url,
            server.request_log.display(),
            std::fs::read_to_string(&server.request_log).unwrap_or_default()
        ));
    }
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

    // --- The real agent CLIs, from the development shell. ---
    let claude = dev_shell_agent("claude");
    let codex = dev_shell_agent("codex");
    let claude_version = agent_version(&claude);
    let codex_version = agent_version(&codex);
    log.record(format_args!(
        "claude {} ({claude_version}), codex {} ({codex_version})",
        claude.display(),
        codex.display()
    ));

    // --- The collector and the scenario servers. ---
    // Where the Manager's SDK environment is delivered (see the module
    // documentation). The path is written into the scripted command, so it
    // must need no shell quoting there.
    let sdk_env_file = scratch.path("sdk.env");
    assert!(
        !sdk_env_file.to_string_lossy().contains(['"', '$', '`', '\\']),
        "the scratch path needs no quoting: {}",
        sdk_env_file.display()
    );
    let collector = OtlpHttpReceiver::start().await;
    // Every answer's usage is distinct, so each LLM span can be matched to
    // the answer it priced.
    let manager = RoleScript {
        role: "manager",
        model: model_defaults::ANTHROPIC,
        overload_first: false,
        answers: vec![
            Answer::tool(
                SPAWN_SUB_SESSIONS.replace(SDK_ENV_PLACEHOLDER, &sdk_env_file.to_string_lossy()),
                1107,
                40,
            ),
            Answer::tool("echo campaign-started > manager.txt", 1207, 41),
            Answer::done(1307, 42),
        ],
    };
    let reviewer = RoleScript {
        role: "reviewer",
        model: model_defaults::ANTHROPIC,
        overload_first: false,
        answers: vec![
            Answer::tool("cat README.md", 1108, 43),
            Answer::done(1208, 44),
        ],
    };
    // The Implementer (Codex, OpenAI Responses) first meets a provider
    // overload, which the capture absorbs; its command carries the canary.
    let implementer = RoleScript {
        role: "implementer",
        model: model_defaults::OPENAI,
        overload_first: true,
        answers: vec![
            Answer::tool(
                format!("GITHUB_TOKEN={canary} sh -c 'echo implemented > implementation.txt'"),
                1111,
                45,
            ),
            Answer::done(1211, 46),
        ],
    };
    let scenario_dir = scratch.path("scenarios");
    let claude_scenario = scenario_dir.join("m5-campaign-claude.yaml");
    let codex_scenario = scenario_dir.join("m5-campaign-codex.yaml");
    for (path, document) in [
        (
            &claude_scenario,
            scenario_document("m5_campaign_claude", &[&manager, &reviewer]),
        ),
        (
            &codex_scenario,
            scenario_document("m5_campaign_codex", &[&implementer]),
        ),
    ] {
        std::fs::write(path, serde_yaml::to_string(&document).unwrap()).unwrap();
    }
    let anthropic = start_scenario_server(
        &proxy,
        &scenario_dir,
        "anthropic",
        &claude_scenario,
        "claude-code",
        &claude_version,
    )
    .await;
    let openai = start_scenario_server(
        &proxy,
        &scenario_dir,
        "openai",
        &codex_scenario,
        "codex",
        &codex_version,
    )
    .await;
    log.record(format_args!(
        "scenario servers: anthropic {} openai {}",
        anthropic.url, openai.url
    ));

    // --- The user's configuration names the collector, with prompts and
    // command arguments as content; the repository switches export on.
    // (OpenTelemetry M6: the endpoint and the content switches are honoured
    // only from a trusted layer, here the user file `$AH_HOME/config.toml`,
    // which the executor's layered resolution reads.) ---
    std::fs::create_dir_all(scratch.path("ah-home")).unwrap();
    std::fs::write(
        scratch.path("ah-home").join("config.toml"),
        format!(
            "[telemetry.otel]\npreset = \"custom\"\nendpoint = \"{}\"\n\
             include_prompts = true\ninclude_command_args = true\n",
            collector.endpoint()
        ),
    )
    .unwrap();
    let workspace = scratch.path("workspace");
    std::fs::create_dir_all(workspace.join(".agents")).unwrap();
    std::fs::write(workspace.join("README.md"), "# campaign\n").unwrap();
    std::fs::write(
        workspace.join(".agents").join("config.toml"),
        "[telemetry.otel]\nenabled = true\nscheduled_delay_ms = 100\nexport_timeout_ms = 5000\n",
    )
    .unwrap();
    git(&workspace, &["init", "--quiet", "-b", "main"]);
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "--quiet", "-m", "initial"]);

    // Codex's own background traffic, off: no update check, no analytics.
    std::fs::write(
        scratch.path("home/.codex/config.toml"),
        "check_for_update_on_startup = false\n\n[analytics]\nenabled = false\n",
    )
    .unwrap();

    // --- The launch environment every session gets. ---
    let s = |path: PathBuf| path.to_string_lossy().into_owned();
    let host_of = |url: &str| url.trim_start_matches("http://").to_string();
    let node_connect_shim = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/ah_node_connect_redirect.cjs");
    assert!(
        node_connect_shim.is_file(),
        "the capture's Node connect shim: {}",
        node_connect_shim.display()
    );
    let mut env: Vec<(String, String)> = vec![
        ("HOME".into(), s(scratch.path("home"))),
        ("_AH_TEST_HOME".into(), s(scratch.path("home"))),
        ("XDG_CONFIG_HOME".into(), s(scratch.path("home/.config"))),
        ("XDG_DATA_HOME".into(), s(scratch.path("home/.local/share"))),
        ("CODEX_HOME".into(), s(scratch.path("home/.codex"))),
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
        ("AH_CLAUDE_BINARY".into(), s(claude.clone())),
        ("AH_CODEX_BINARY".into(), s(codex.clone())),
        // Placeholder keys: the scenario servers ignore them. The Codex
        // capture's key pins its provider origin.
        (
            "AH_REQUEST_CAPTURE_CODEX_API_KEY".into(),
            PLACEHOLDER_KEY.into(),
        ),
        ("ANTHROPIC_API_KEY".into(), PLACEHOLDER_KEY.into()),
        ("AH_LLM_API_PROXY_BIN".into(), s(proxy.clone())),
        ("AH_CMDTRACE_SHIM_PATH".into(), s(shim.clone())),
        ("AH_NODE_CONNECT_SHIM_PATH".into(), s(node_connect_shim)),
        // The capture routes each provider host to its scenario server, and
        // every other host the agents know to a closed port.
        (
            "AH_REQUEST_CAPTURE_ROUTES".into(),
            std::iter::once(format!(
                "api.anthropic.com=http://{}",
                host_of(&anthropic.url)
            ))
            .chain(std::iter::once(format!(
                "api.openai.com=http://{}",
                host_of(&openai.url)
            )))
            .chain(BLACKHOLED_HOSTS.iter().map(|host| format!("{host}={EGRESS_BLACKHOLE}")))
            .collect::<Vec<_>>()
            .join(";"),
        ),
        ("AH_REQUEST_CAPTURE_ORIGINS".into(), "127.0.0.1:9".into()),
        // No egress: Claude Code's and Codex's own background traffic off,
        // and every proxy-honouring connection that is not to loopback sent
        // to a closed port. (The capture overrides these for the Codex
        // process with its own MITM proxy, whose routes are above.)
        (
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
            "1".into(),
        ),
        ("DISABLE_AUTOUPDATER".into(), "1".into()),
        ("DISABLE_TELEMETRY".into(), "1".into()),
        ("DISABLE_ERROR_REPORTING".into(), "1".into()),
        ("NO_PROXY".into(), "localhost,127.0.0.1,::1".into()),
        ("no_proxy".into(), "localhost,127.0.0.1,::1".into()),
        ("NO_COLOR".into(), "1".into()),
    ];
    for name in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
    ] {
        env.push((name.into(), EGRESS_BLACKHOLE.into()));
    }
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
        "AH_CMDTRACE_SOCKET",
        "AH_SDK_TOKEN",
        "AH_SDK_BASE_URL",
        "AH_TASK_ID",
        "ANTHROPIC_BASE_URL",
        "OPENAI_BASE_URL",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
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
    // A session listener of the server's own, as the daemon binds one (`ah
    // daemon`, `BoundServer::with_session_listener`): the task names no
    // sandbox, so its agents run under the launcher's default profile, `local`
    // (`specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared Flags),
    // and a sandboxed session holding a capability token reaches the daemon
    // only through that listener, never through the main REST port.
    let session_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the session listener");
    config.session_listener_addr = Some(session_listener.local_addr().expect("listener address"));
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("dependencies");
    let (state, executor) = deps.into_state_with_abort_handles();
    let sdk_tokens = state.sdk_tokens.clone();
    let server = Server::with_state(state.config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind").with_session_listener(session_listener);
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
    // The Manager's SDK environment: what a manager launch is given, minted
    // the way those launches mint it, for this task and the Manager's
    // session (see the module documentation). Written whole, then renamed,
    // so the scripted command never sources half of it.
    let mut sdk_env = ah_rest_server::sdk_auth::manager_sdk_environment_for_session_launch(
        &sdk_tokens,
        &task.task_id,
        None,
        &manager_id,
        &format!("{base_url}/api/v1"),
    )
    .expect("the manager SDK environment");
    sdk_env.push(("AH_TASK_ID".to_string(), task.task_id.clone()));
    // The base URL is not delivered: the Manager runs in the local sandbox,
    // which gives the session its REST server itself, as the session
    // listener (`AH_SDK_BASE_URL`; `specs/Sandboxing/Local-Sandboxing-on-Linux.md`
    // §7, "Necessary services"). The main REST port this one names is not
    // reachable from there.
    assert!(
        sdk_env.iter().any(
            |(name, value)| name == "AH_SDK_BASE_URL" && value == &format!("{base_url}/api/v1")
        ),
        "the launch's SDK environment names the main port: {sdk_env:?}"
    );
    sdk_env.retain(|(name, _)| name != "AH_SDK_BASE_URL");
    let sdk_env_text: String = sdk_env
        .iter()
        .map(|(name, value)| format!("export {name}='{value}'\n"))
        .collect();
    let partial = sdk_env_file.with_extension("partial");
    std::fs::write(&partial, sdk_env_text).unwrap();
    std::fs::rename(&partial, &sdk_env_file).unwrap();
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
            record_scenario_logs(&mut log, &[&anthropic, &openai]);
            panic!("the campaign did not finish: {statuses:?} ({listed})");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    log.record(format_args!("sessions {sessions:?}"));
    record_scenario_logs(&mut log, &[&anthropic, &openai]);
    for (id, status) in &sessions {
        assert_eq!(*status, SessionStatus::Completed, "session {id} completed");
    }

    // --- The trace, once every exporter has delivered. ---
    let scripts = [&manager, &reviewer, &implementer];
    let expected_llm_spans: usize = scripts.iter().map(|script| script.answers.len()).sum();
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
        let role = span_string_attribute(span, "ah.role").unwrap_or_default().to_string();
        // The Implementer runs the agent it was spawned with; the Reviewer,
        // which named none, the task's own.
        let expected_agent = match role.as_str() {
            "implementation" => AgentSoftware::Codex,
            _ => AgentSoftware::Claude,
        };
        assert_eq!(
            client.get_session(id).await.unwrap().agent.agent.software,
            expected_agent,
            "the {role} sub-session's agent"
        );
        roles.push(role);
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

    // Accurate cost: each scripted answer's LLM span is priced at the
    // built-in table's price of the usage the scenario reported for it, on
    // the model the provider answered as.
    let prices = ah_llm_cost::PriceTable::builtin().unwrap();
    let today = Some(chrono::Utc::now().date_naive());
    for script in &scripts {
        for answer in &script.answers {
            let matching: Vec<&&Span> = llm_spans
                .iter()
                .filter(|s| {
                    span_int_attribute(s, "gen_ai.usage.input_tokens")
                        == Some(answer.input_tokens as i64)
                        && span_int_attribute(s, "gen_ai.usage.output_tokens")
                            == Some(answer.output_tokens as i64)
                })
                .collect();
            let label = format!(
                "{} answer {}/{}",
                script.role, answer.input_tokens, answer.output_tokens
            );
            assert_eq!(matching.len(), 1, "{label}: one LLM span");
            let span = matching[0];
            assert_eq!(
                span_string_attribute(span, "gen_ai.response.model"),
                Some(script.model),
                "{label}"
            );
            let tokens = ah_llm_cost::UsageBreakdown {
                uncached_input: answer.input_tokens,
                output: answer.output_tokens,
                ..Default::default()
            };
            let (_, cost) =
                prices.cost(script.model, &tokens, today).expect("the scenario model is priced");
            let reported = double_attribute(span, "ah.cost.usd").expect("ah.cost.usd");
            assert!(
                (reported - cost.total()).abs() < 1e-9,
                "{label}: ah.cost.usd {reported} != {}",
                cost.total()
            );
        }
    }
    // Every other LLM span (a request the agent CLI makes on its own, which
    // the scenario server answers itself) is priced exactly too: the table's
    // price of the usage it reports, on the model it was answered as.
    for span in &llm_spans {
        let tokens = |key: &str| {
            span_int_attribute(span, key)
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or_else(|| panic!("{}: no {key}", span.name))
        };
        let model = span_string_attribute(span, "gen_ai.response.model")
            .unwrap_or_else(|| panic!("{}: no gen_ai.response.model", span.name));
        let usage = ah_llm_cost::UsageBreakdown {
            uncached_input: tokens("ah.llm.usage.uncached_input_tokens"),
            cache_read: tokens("gen_ai.usage.cache_read.input_tokens"),
            cache_write_5m: tokens("ah.llm.usage.cache_write_5m_tokens"),
            cache_write_1h: tokens("ah.llm.usage.cache_write_1h_tokens"),
            cache_write_default: tokens("gen_ai.usage.cache_creation.input_tokens")
                .saturating_sub(tokens("ah.llm.usage.cache_write_5m_tokens"))
                .saturating_sub(tokens("ah.llm.usage.cache_write_1h_tokens")),
            output: tokens("gen_ai.usage.output_tokens"),
        };
        let (_, cost) =
            prices.cost(model, &usage, today).unwrap_or_else(|| panic!("{model} is priced"));
        let reported = double_attribute(span, "ah.cost.usd")
            .unwrap_or_else(|| panic!("{}: no ah.cost.usd", span.name));
        assert!(
            (reported - cost.total()).abs() < 1e-9,
            "{}: ah.cost.usd {reported} != {}",
            span.name,
            cost.total()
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
        "the canary leaked to the collector: {:?}",
        leak_locations(&collector, ah_otel::self_test::CANARY_PREFIX)
    );
    assert!(
        !contains(&raw, ah_otel::self_test::CANARY_PREFIX.as_bytes()),
        "a canary prefix leaked to the collector: {:?}",
        leak_locations(&collector, ah_otel::self_test::CANARY_PREFIX)
    );

    for handle in executor {
        handle.abort();
    }
    let _ = shutdown.send(());
    let _ = serving.await;
}
