// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M12's command and real-agent tests
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`):
//!
//! - `sac_m12_explain_shows_shadowed_shared_value` and
//!   `sac_m12_deprecated_alias_after_promotion` run the real `ah` binary
//!   (`ah config <key> --explain`, `ah agent-config preview`) over a real
//!   user configuration and a repository's `.agents/config.toml`;
//! - `sac_m9_cursor_gui_aliases_are_not_subcommands` runs the real `ah`
//!   binary to show that the Cursor GUI's aliases (`cursor-app`, and
//!   SAC-M9's `grok-build-app`) are not `ah <agent>` subcommands;
//! - `sac_m12_agent_specific_value_in_effect` observes one agent-specific
//!   key per agent that has one, and one native leaf for Amp and Muse, in
//!   effect in the installed agents (SAC-AREQ4).
//!
//! The real-agent test resolves the configuration with the real resolver,
//! plans it with the real translator against each agent's probed version,
//! delivers it into a session-private home exactly as a launch does
//! (`AgentConfigPlan::deliver`), and runs the installed agent with that
//! delivery. Where a value takes effect only in a model turn, the agent's
//! model endpoint is a local HTTP server in this test that records each
//! request and answers it (with an error, a one-message reply, or a `write`
//! tool call). That server is the one stand-in, justified: no real model is
//! called and no credential is used, and the requests it records are exactly
//! what the agent sent, which is where the value's effect is observed (the
//! request body), or the server's scripted tool call lets the agent's own
//! formatter run on a file it wrote. Every agent runs with `HOME`, the
//! `XDG_*` directories (the runtime directory included) and its own home
//! variable in a fresh temporary directory, a dummy key, and under
//! `dbus-run-session` (a private session bus), so it can reach neither the
//! user's own agent configuration nor the operator's keyring or stored
//! logins. A missing agent is a named skip (`ci_skip_tracker`); with
//! `AH_TEST_REQUIRE_REAL_AGENTS=1` it fails the test.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::HashSet;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput;
use ah_scenario_format::agent_question::config_facet::config_facet;
use serde_json::Value;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/installed_agent.rs"]
mod installed_agent;

const SUITE: &str = "agent-config-sac-m12";
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// The runner's own variables that would steer `ah` elsewhere.
const AMBIENT: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "AH_CONFIG",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_SESSION_ID",
    "_AH_TEST_HOME",
];

fn record(log: &mut FailureLog, label: &str, value: &str) {
    log.note(&format!("== {label}\n{value}"));
}

fn text(output: &Output) -> String {
    format!(
        "status: {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(out.status.success(), "git {args:?}: {}", text(&out));
}

/// A developer home, an `AH_HOME` whose user configuration is `user`, and a
/// repository whose `.agents/config.toml` is `repo`.
struct Fixture {
    _root: tempfile::TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new(user: &str, repo_config: &str) -> Self {
        let root = tempfile::TempDir::new().expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let home = base.join("home");
        let ah_home = base.join("ah-home");
        let repo = base.join("repo");
        for dir in [&home, &ah_home, &repo] {
            std::fs::create_dir_all(dir).expect("fixture dir");
        }
        std::fs::write(ah_home.join("config.toml"), user).expect("user config");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(".agents")).unwrap();
        std::fs::write(repo.join(".agents/config.toml"), repo_config).unwrap();
        Self {
            _root: root,
            home,
            ah_home,
            repo,
        }
    }

    fn ah(&self, args: &[&str]) -> Output {
        let mut command = Command::new(ah_bin());
        for name in AMBIENT {
            command.env_remove(name);
        }
        command
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.db"))
            .env("AH_LOG_LEVEL", "error")
            .reliable_output()
            .expect("run ah")
    }
}

/// `ah config agent-config.web-search --explain` lists the repository's
/// shared value as shadowed for Codex, naming the per-agent key and its
/// layer.
#[test]
fn sac_m12_explain_shows_shadowed_shared_value() {
    let mut log = FailureLog::new(SUITE, "sac_m12_explain_shows_shadowed_shared_value");
    let fixture = Fixture::new(
        "[agent-config.agents.codex]\nweb-search = false\n",
        "[agent-config]\nweb-search = true\n",
    );
    let out = fixture.ah(&["config", "agent-config.web-search", "--explain"]);
    log.output("explain web-search", &out);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let shadow = stdout
        .lines()
        .find(|line| line.contains("shadowed for codex"))
        .unwrap_or_else(|| panic!("no shadowed line: {stdout}"));
    assert!(
        shadow.contains("agent-config.agents.codex.web-search = false"),
        "{shadow}"
    );
    assert!(shadow.contains("shared value true"), "{shadow}");
    assert!(
        shadow.contains("user"),
        "the per-agent layer is named: {shadow}"
    );
    assert!(
        shadow.contains("repo"),
        "the shared layer is named: {shadow}"
    );
    assert!(
        stdout.contains("agent-config.web-search = true: from the"),
        "the shared value itself: {stdout}"
    );
    // The per-agent key explains itself, naming what it shadows.
    let out = fixture.ah(&[
        "config",
        "agent-config.agents.codex.web-search",
        "--explain",
    ]);
    log.output("explain per-agent", &out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("agent-config.agents.codex.web-search = false")
            && stdout.contains("per-agent form")
            && stdout.contains("shadows the shared value true"),
        "{stdout}"
    );
}

/// `ah config --explain` shows an agent's canonical configuration name
/// (`Agent-Specific.md` § Agent names): a value written under an alias (the
/// binary's `agy`, the GUI's `cursor-gui`) is explained under
/// `antigravity-cli` and `cursor`, whether the question names the alias or
/// the canonical name.
#[test]
fn sac_m12_explain_shows_canonical_agent_names() {
    let mut log = FailureLog::new(SUITE, "sac_m12_explain_shows_canonical_agent_names");
    let fixture = Fixture::new(
        "[agent-config.agents.agy]\nweb-search = false\n\n\
         [agent-config.agents.cursor-gui]\nmodel = \"gui-model\"\n",
        "[agent-config]\nweb-search = true\n",
    );
    let out = fixture.ah(&["config", "agent-config.web-search", "--explain"]);
    log.output("explain web-search", &out);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let shadow = stdout
        .lines()
        .find(|line| line.contains("shadowed for antigravity-cli"))
        .unwrap_or_else(|| panic!("no line for the canonical name: {stdout}"));
    assert!(
        shadow.contains("agent-config.agents.antigravity-cli.web-search = false"),
        "{shadow}"
    );
    assert!(
        !stdout.contains("agents.agy"),
        "the alias is not shown: {stdout}"
    );

    for (question, canonical) in [
        (
            "agent-config.agents.agy",
            "agent-config.agents.antigravity-cli.web-search = false",
        ),
        (
            "agent-config.agents.antigravity-cli",
            "agent-config.agents.antigravity-cli.web-search = false",
        ),
        (
            "agent-config.agents.cursor-gui",
            "agent-config.agents.cursor.model = \"gui-model\"",
        ),
        (
            "agent-config.agents.cursor-app",
            "agent-config.agents.cursor.model = \"gui-model\"",
        ),
        (
            "agent-config.agents.grok-build-app",
            "agent-config.agents.cursor.model = \"gui-model\"",
        ),
        (
            "agent-config.agents.cursor",
            "agent-config.agents.cursor.model = \"gui-model\"",
        ),
    ] {
        let out = fixture.ah(&["config", question, "--explain"]);
        log.output(question, &out);
        assert!(out.status.success(), "{question}: {}", text(&out));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains(canonical), "{question}: {stdout}");
    }
    // The Cursor CLI is not the bare `cursor`: its question shows nothing of
    // the GUI's value.
    let out = fixture.ah(&["config", "agent-config.agents.cursor-agent", "--explain"]);
    log.output("cursor-agent", &out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("gui-model"), "{stdout}");
}

/// SAC-M9: `ah <agent>` names agent binaries only, without aliases (the
/// operator's ruling of 2026-12-09): `ah cursor-gui` is the GUI launcher's
/// own subcommand, while the Cursor GUI's aliases `cursor-app` and
/// `grok-build-app`, which `--agent` reads (`task::tests::
/// parse_task_agent_cursor_gui_aliases`), are not subcommands.
#[test]
fn sac_m9_cursor_gui_aliases_are_not_subcommands() {
    let mut log = FailureLog::new(SUITE, "sac_m9_cursor_gui_aliases_are_not_subcommands");
    let fixture = Fixture::new("", "");
    // `ah <agent>` names agent binaries only, without aliases (the
    // operator's ruling of 2026-12-09): `ah cursor-gui` is the GUI
    // launcher's own subcommand, and neither alias is a subcommand.
    let out = fixture.ah(&["cursor-gui", "--help"]);
    log.output("ah cursor-gui --help", &out);
    assert!(
        out.status.success(),
        "`ah cursor-gui` is a subcommand: {}",
        text(&out)
    );
    for alias in ["cursor-app", "grok-build-app"] {
        let out = fixture.ah(&[alias, "--help"]);
        log.output(&format!("ah {alias} --help"), &out);
        assert!(
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains("unrecognized subcommand"),
            "`ah {alias}` is not a subcommand: {}",
            text(&out)
        );
    }
}

/// An agent-specific key promoted to a shared key (Qwen Code's
/// `side-models.fast`, promoted to `agents.<agent>.secondary-model`) is still
/// accepted as its per-agent form, with a deprecation line in `ah config`
/// and in the launch report.
#[test]
fn sac_m12_deprecated_alias_after_promotion() {
    let mut log = FailureLog::new(SUITE, "sac_m12_deprecated_alias_after_promotion");
    let fixture = Fixture::new(
        "[agent-config.agents.qwen.side-models]\nfast = \"qwen-flash\"\nvision = \"qwen-vl\"\n",
        "",
    );
    let out = fixture.ah(&["config", "agent-config.agents.qwen", "--explain"]);
    log.output("explain qwen", &out);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("agent-config.agents.qwen.secondary-model = \"qwen-flash\""),
        "the alias sets the promoted key: {stdout}"
    );
    let deprecation = stdout
        .lines()
        .find(|line| line.contains("deprecated:"))
        .unwrap_or_else(|| panic!("no deprecation line: {stdout}"));
    assert!(
        deprecation.contains("agent-config.agents.qwen.side-models.fast")
            && deprecation.contains("use `agent-config.agents.qwen.secondary-model`"),
        "{deprecation}"
    );

    let out = fixture.ah(&["agent-config", "preview", "--agent", "qwen", "--json"]);
    log.output("preview qwen", &out);
    assert!(out.status.success(), "{}", text(&out));
    let report: Value = serde_json::from_slice(&out.stdout).expect("the --json report parses");
    let item = report["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["key"] == "agent-config.agents.qwen.side-models.fast")
        .unwrap_or_else(|| panic!("no alias line: {report}"));
    assert!(
        item["detail"].as_str().is_some_and(|detail| detail.contains("deprecated:")),
        "{item}"
    );
    // Anti-vacuity: the alias's sibling is an ordinary agent-specific line.
    assert!(
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["key"] == "agent-config.agents.qwen.side-models"),
        "{report}"
    );
}

// ---------------------------------------------------------------------------
// The real-agent test
// ---------------------------------------------------------------------------

/// What the stand-in model endpoint answers.
#[derive(Clone, Copy)]
enum Answer {
    /// HTTP 400 with an error body: the request is recorded, the turn ends.
    Error,
    /// An OpenAI Responses stream with one assistant message `done`; a `GET`
    /// lists `model`.
    Responses { model: &'static str },
    /// OpenAI chat completions: the first request with a `write` tool gets a
    /// `write` call of `path` with `unformatted`, every later one `done`.
    ChatWrite { path: &'static str },
}

/// A local HTTP server that records each request's path and JSON body.
struct ModelEndpoint {
    port: u16,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ModelEndpoint {
    fn start(answer: Answer, workspace: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the model endpoint");
        let port = listener.local_addr().expect("address").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let recorded = Arc::clone(&recorded);
                let workspace = workspace.clone();
                std::thread::spawn(move || {
                    let _ = serve(stream, answer, &recorded, &workspace);
                });
            }
        });
        Self { port, requests }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn bodies(&self) -> Vec<(String, Value)> {
        self.requests.lock().expect("requests").clone()
    }
}

fn serve(
    stream: TcpStream,
    answer: Answer,
    recorded: &Mutex<Vec<(String, Value)>>,
    workspace: &Path,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line)? == 0 {
            return Ok(());
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();
        let mut length = 0usize;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header)?;
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        recorded
            .lock()
            .expect("requests")
            .push((format!("{method} {path}"), body.clone()));
        let (status, content_type, payload) = respond(answer, &method, &body, workspace);
        write!(
            writer,
            "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\r\n",
            payload.len()
        )?;
        writer.write_all(payload.as_bytes())?;
        writer.flush()?;
    }
}

fn respond(
    answer: Answer,
    method: &str,
    body: &Value,
    workspace: &Path,
) -> (&'static str, &'static str, String) {
    match answer {
        Answer::Error => (
            "400 Bad Request",
            "application/json",
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"stand-in model endpoint"}}"#
                .to_string(),
        ),
        Answer::Responses { model } if method == "GET" => (
            "200 OK",
            "application/json",
            serde_json::json!({"object": "list", "data": [{"id": model, "object": "model", "created": 0, "owned_by": "test"}]})
                .to_string(),
        ),
        Answer::Responses { model } => {
            let item = serde_json::json!({"id": "msg_1", "type": "message", "role": "assistant", "status": "completed", "content": [{"type": "output_text", "text": "done", "annotations": []}]});
            let response = serde_json::json!({"id": "resp_1", "object": "response", "created_at": 0, "status": "completed", "model": model, "output": [item], "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2, "input_tokens_details": {"cached_tokens": 0}, "output_tokens_details": {"reasoning_tokens": 0}}});
            if body.get("stream") != Some(&Value::Bool(true)) {
                return ("200 OK", "application/json", response.to_string());
            }
            let mut in_progress = response.clone();
            in_progress["status"] = "in_progress".into();
            in_progress["output"] = serde_json::json!([]);
            let events = [
                ("response.created", serde_json::json!({"type": "response.created", "sequence_number": 0, "response": in_progress})),
                ("response.output_item.added", serde_json::json!({"type": "response.output_item.added", "sequence_number": 1, "output_index": 0, "item": {"id": "msg_1", "type": "message", "role": "assistant", "status": "in_progress", "content": []}})),
                ("response.output_text.delta", serde_json::json!({"type": "response.output_text.delta", "sequence_number": 2, "item_id": "msg_1", "output_index": 0, "content_index": 0, "delta": "done"})),
                ("response.output_item.done", serde_json::json!({"type": "response.output_item.done", "sequence_number": 3, "output_index": 0, "item": item})),
                ("response.completed", serde_json::json!({"type": "response.completed", "sequence_number": 4, "response": response})),
            ];
            let stream: String = events
                .iter()
                .map(|(name, event)| format!("event: {name}\ndata: {event}\n\n"))
                .collect();
            ("200 OK", "text/event-stream", stream)
        }
        Answer::ChatWrite { path } => {
            let base = serde_json::json!({"id": "x", "object": "chat.completion.chunk", "created": 0, "model": body.get("model")});
            let offers_write = body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "write"));
            let answered = body["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"));
            let chunk = |choice: Value| {
                let mut chunk = base.clone();
                chunk["choices"] = serde_json::json!([choice]);
                format!("data: {chunk}\n\n")
            };
            let mut stream = String::new();
            if offers_write && !answered {
                let arguments = serde_json::json!({
                    "filePath": workspace.join(path).display().to_string(),
                    "content": "unformatted\n",
                })
                .to_string();
                stream.push_str(&chunk(serde_json::json!({"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "write", "arguments": arguments}}]}, "finish_reason": null})));
                stream.push_str(&chunk(serde_json::json!({"index": 0, "delta": {}, "finish_reason": "tool_calls"})));
            } else {
                stream.push_str(&chunk(serde_json::json!({"index": 0, "delta": {"role": "assistant", "content": "done"}, "finish_reason": null})));
                stream.push_str(&chunk(serde_json::json!({"index": 0, "delta": {}, "finish_reason": "stop"})));
            }
            stream.push_str("data: [DONE]\n\n");
            ("200 OK", "text/event-stream", stream)
        }
    }
}

fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let document: Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        std::slice::from_ref(&layer),
        SessionPolicy::UNRESTRICTED,
        &HashSet::<ah_config_types::agent_config::ConsentQuery>::new(),
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// A session's private directories: an Agent Harbor-managed home, a session
/// directory and a git workspace.
struct Session {
    _root: tempfile::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    context: DeliveryContext,
}

impl Session {
    fn new() -> Self {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sac-m12");
        std::fs::create_dir_all(&base).expect("the test directory");
        let root_dir =
            tempfile::Builder::new().prefix("sac-m12-").tempdir_in(&base).expect("tempdir");
        let root = root_dir.path().canonicalize().expect("canonical root");
        let home = root.join("home");
        let workspace = root.join("workspace");
        for dir in [".codex", ".grok", ".minimax", ".config"] {
            std::fs::create_dir_all(home.join(dir)).expect("home dir");
        }
        std::fs::create_dir_all(&workspace).expect("workspace");
        git(&workspace, &["init", "-q"]);
        let context = DeliveryContext {
            session_dir: root.join("session"),
            home: AgentHome::Managed(home.clone()),
            workspace: workspace.clone(),
            first_turn: false,
        };
        Self {
            _root: root_dir,
            home,
            workspace,
            context,
        }
    }

    fn plan(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: &str,
    ) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan_for_launch(
            &inputs,
            &TargetAgent::new(agent, Some(version.to_string())),
            &self.context,
            &LaunchFacts {
                non_interactive: Some(true),
                ..LaunchFacts::default()
            },
        )
    }

    /// A command for `program` with the session's private home, the plan's
    /// variables, and nothing of the runner's own agent state.
    ///
    /// The agent runs under `dbus-run-session` with a runtime directory of
    /// the session's own, so its keyring or secret-service client reaches a
    /// private, empty session bus and never the operator's keyring or stored
    /// logins (the operator's rule of 2026-12-08 for every real-agent run).
    fn command(&self, program: &str, plan: &AgentConfigPlan) -> Command {
        let runtime = self.home.join(".run");
        std::fs::create_dir_all(&runtime).expect("runtime dir");
        std::fs::set_permissions(
            &runtime,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("runtime dir mode");
        let mut command = Command::new(dbus_run_session());
        command.arg("--").arg(program);
        command
            .env("XDG_RUNTIME_DIR", &runtime)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("GNOME_KEYRING_CONTROL")
            .env_remove("SSH_AUTH_SOCK")
            .current_dir(&self.workspace)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("GROK_HOME", self.home.join(".grok"))
            .env("MINIMAX_DATA_DIR", self.home.join(".minimax"))
            .env("MUSE_HOME", self.home.join(".muse"))
            .stdin(std::process::Stdio::null());
        for name in [
            "OPENCODE_CONFIG",
            "OPENCODE_TUI_CONFIG",
            "OPENCODE_CONFIG_CONTENT",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "OPENAI_HOST",
            "GOOSE_PROVIDER",
            "GOOSE_MODEL",
            "COPILOT_PROVIDER_BASE_URL",
            "COPILOT_MODEL",
            "XAI_API_KEY",
            "AMP_API_KEY",
            "AMP_URL",
        ] {
            command.env_remove(name);
        }
        for (name, value) in &plan.delivery.env {
            command.env(name, value);
        }
        command
    }
}

/// `dbus-run-session`, which every real-agent run needs (its private
/// session bus isolates the keyring); its absence fails the test rather than
/// running an agent that could reach the operator's keyring.
fn dbus_run_session() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain([
            PathBuf::from("/run/current-system/sw/bin"),
            PathBuf::from("/usr/bin"),
        ])
        .map(|dir| dir.join("dbus-run-session"))
        .find(|candidate| candidate.is_file())
        .expect("dbus-run-session isolates the agent's keyring; install it to run this test")
}

fn agent_program(agent: &str) -> String {
    let variable = format!("AH_{}_BINARY", agent.to_ascii_uppercase().replace('-', "_"));
    installed_agent::installed_agent_program(agent, &variable).map_or_else(
        || agent.to_string(),
        |path| path.to_string_lossy().into_owned(),
    )
}

fn probe_version(program: &str) -> Option<String> {
    // Even `--version` runs isolated: a private home and session bus.
    let home = tempfile::tempdir().ok()?;
    let output = Command::new(dbus_run_session())
        .args(["--", program, "--version"])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("XDG_DATA_HOME", home.path().join(".local/share"))
        .env("XDG_STATE_HOME", home.path().join(".local/state"))
        .env("XDG_CACHE_HOME", home.path().join(".cache"))
        .env("XDG_RUNTIME_DIR", home.path())
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The agent, or a named skip: not installed, or no capability record of
/// `key` covers its version.
fn installed(
    program: &str,
    software: AgentSoftware,
    key: &str,
    missing: &mut Vec<String>,
) -> Option<(String, String)> {
    let path = agent_program(program);
    let Some(version) = probe_version(&path) else {
        missing.push(format!(
            "{}: `{program}` is not installed",
            software.cli_arg()
        ));
        return None;
    };
    if config_facet(software, Some(&version), key).basis.is_none() {
        missing.push(format!(
            "{}: {path} reports {version:?}, which no capability record of {key} covers",
            software.cli_arg()
        ));
        return None;
    }
    Some((path, version))
}

fn assert_delivered(plan: &AgentConfigPlan, key: &str, log: &mut FailureLog) {
    let line = plan
        .report
        .lines
        .iter()
        .find(|line| line.key == key)
        .unwrap_or_else(|| panic!("no report line {key}: {:#?}", plan.report.lines));
    record(log, &format!("report line {key}"), &format!("{line:?}"));
    assert_eq!(
        line.result,
        ReportResult::Delivered,
        "{key} is listed delivered in the launch report: {line:?}"
    );
}

/// Every request body as one string, for a substring search.
fn all_bodies(endpoint: &ModelEndpoint) -> String {
    endpoint
        .bodies()
        .iter()
        .map(|(_, body)| body.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// One agent-specific key per agent that has one (Claude Code `language`,
/// Codex `model-verbosity`, Copilot `start-mode`, OpenCode
/// `formatters.<name>`, Goose `builtin-extensions`, Grok `goal`, MiniMax
/// `prompt-mode`) and one native leaf for Amp and Muse, each observed in
/// effect in the installed agent and listed delivered in its launch report
/// (SAC-AREQ4).
#[test]
fn sac_m12_agent_specific_value_in_effect() {
    let mut log = FailureLog::new(SUITE, "sac_m12_agent_specific_value_in_effect");
    let mut missing = Vec::new();
    let mut observed = Vec::new();

    // ---- Claude Code `language`: "Always respond in French" in the request.
    if let Some((program, version)) = installed(
        "claude",
        AgentSoftware::Claude,
        "agents.claude.language",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user("[agent-config.agents.claude]\nlanguage = \"French\"\n"),
            AgentSoftware::Claude,
            &version,
        );
        assert_delivered(&plan, "agent-config.agents.claude.language", &mut log);
        let _delivered = plan.deliver().expect("delivery");
        let endpoint = ModelEndpoint::start(Answer::Error, session.workspace.clone());
        let output = session
            .command(&program, &plan)
            .args(["-p", "hi", "--model", "claude-haiku-4-5"])
            .args(&plan.delivery.launch_args)
            .env("ANTHROPIC_BASE_URL", endpoint.url())
            .env("ANTHROPIC_API_KEY", "dummy-key")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("CLAUDE_CODE_MAX_RETRIES", "0")
            .reliable_output()
            .expect("run claude");
        record(&mut log, &format!("claude {version}"), &text(&output));
        let bodies = all_bodies(&endpoint);
        record(&mut log, "claude requests", &bodies);
        assert!(
            bodies.contains("Always respond in French"),
            "the language reaches the model request"
        );
        observed.push(format!("claude {version}: language in the model request"));
    }

    // ---- Codex `model-verbosity`: `text.verbosity = "high"` in the request
    // (gpt-5.5's own default is "low").
    if let Some((program, version)) = installed(
        "codex",
        AgentSoftware::Codex,
        "agents.codex.model-verbosity",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user("[agent-config.agents.codex]\nmodel-verbosity = \"high\"\n"),
            AgentSoftware::Codex,
            &version,
        );
        assert_delivered(&plan, "agent-config.agents.codex.model-verbosity", &mut log);
        let _delivered = plan.deliver().expect("delivery");
        let endpoint = ModelEndpoint::start(Answer::Error, session.workspace.clone());
        // The test plays the launcher's part: its own provider override.
        let provider = format!(
            "model_providers.ahtest={{ name = \"ahtest\", base_url = \"{}/v1\", env_key = \"AH_TEST_KEY\", wire_api = \"responses\" }}",
            endpoint.url()
        );
        let output = session
            .command(&program, &plan)
            .args(["exec", "--skip-git-repo-check", "-m", "gpt-5.5", "-c"])
            .arg(provider)
            .args(["-c", "model_provider=\"ahtest\""])
            .args(&plan.delivery.launch_args)
            .arg("hi")
            .env("AH_TEST_KEY", "dummy")
            .reliable_output()
            .expect("run codex");
        record(&mut log, &format!("codex {version}"), &text(&output));
        let requests = endpoint.bodies();
        record(&mut log, "codex requests", &format!("{requests:#?}"));
        assert!(
            requests.iter().any(|(_, body)| body["text"]["verbosity"] == "high"),
            "the verbosity reaches the model request"
        );
        observed.push(format!(
            "codex {version}: model-verbosity in the model request"
        ));
    }

    // ---- OpenCode `formatters.<name>`: the formatter rewrites the file the
    // model's `write` call created.
    if let Some((program, version)) = installed(
        "opencode",
        AgentSoftware::Opencode,
        "agents.opencode.formatters",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user(
                "[agent-config.agents.opencode.formatters.ahfmt]\n\
                 command = [\"sh\", \"-c\", \"echo formatted-by-ah > \\\"$1\\\"\", \"sh\", \"$FILE\"]\n\
                 extensions = [\".ahx\"]\n",
            ),
            AgentSoftware::Opencode,
            &version,
        );
        assert_delivered(
            &plan,
            "agent-config.agents.opencode.formatters.ahfmt",
            &mut log,
        );
        let _delivered = plan.deliver().expect("delivery");
        let endpoint = ModelEndpoint::start(
            Answer::ChatWrite { path: "a.ahx" },
            session.workspace.clone(),
        );
        // The launcher's part: its provider, in `OPENCODE_CONFIG_CONTENT`.
        let provider = serde_json::json!({
            "provider": {"ahtest": {"npm": "@ai-sdk/openai-compatible", "name": "ahtest",
                "options": {"baseURL": format!("{}/v1", endpoint.url()), "apiKey": "dummy"},
                "models": {"m": {"name": "m", "tool_call": true}}}},
            "permission": {"edit": "allow", "bash": "allow"},
        });
        let output = session
            .command(&program, &plan)
            .env("OPENCODE_CONFIG_CONTENT", provider.to_string())
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .args(["run", "-m", "ahtest/m", "write the file"])
            .reliable_output()
            .expect("run opencode");
        record(&mut log, &format!("opencode {version}"), &text(&output));
        let written = std::fs::read_to_string(session.workspace.join("a.ahx")).unwrap_or_default();
        record(&mut log, "a.ahx", &written);
        assert_eq!(
            written.trim(),
            "formatted-by-ah",
            "the formatter ran on the written file"
        );
        observed.push(format!(
            "opencode {version}: formatters.ahfmt ran after the model's write"
        ));
    }

    // ---- Grok `goal = false`: `/goal` reaches the model as a plain query
    // (with goal mode on, its default, the request carries the goal plan).
    if let Some((program, version)) = installed(
        "grok",
        AgentSoftware::Grok,
        "agents.grok.goal",
        &mut missing,
    ) {
        let mut goal_plan_seen = Vec::new();
        for goal in [None, Some(false)] {
            let session = Session::new();
            let config = match goal {
                Some(value) => format!("[agent-config.agents.grok]\ngoal = {value}\n"),
                None => "[agent-config.agents.grok]\nmodel = \"ahtest-model\"\n".to_string(),
            };
            let plan = session.plan(&resolve_user(&config), AgentSoftware::Grok, &version);
            if goal.is_some() {
                assert_delivered(&plan, "agent-config.agents.grok.goal", &mut log);
            }
            let endpoint = ModelEndpoint::start(
                Answer::Responses {
                    model: "ahtest-model",
                },
                session.workspace.clone(),
            );
            // The launcher's rewrite of `$GROK_HOME/config.toml`: its own
            // endpoint, with the session's values merged over it.
            let mut table: toml::Table = toml::from_str(&format!(
                "[endpoints]\nmodels_base_url = \"{0}/v1\"\n\n[model.ahtest-model]\nmodel = \"ahtest-model\"\nbase_url = \"{0}/v1\"\napi_backend = \"responses\"\nenv_key = \"XAI_API_KEY\"\n",
                endpoint.url()
            ))
            .expect("grok config");
            if let Some(keyed) =
                plan.delivery.keyed_files.iter().find(|k| k.path.ends_with(".grok/config.toml"))
            {
                let values: toml::Table = toml::Value::try_from(&keyed.values)
                    .expect("TOML values")
                    .try_into()
                    .expect("table");
                for (key, value) in values {
                    table.insert(key, value);
                }
            }
            std::fs::write(
                session.home.join(".grok/config.toml"),
                toml::to_string(&table).unwrap(),
            )
            .unwrap();
            let output = session
                .command(&program, &plan)
                .args(["-p", "/goal say hi", "-m", "ahtest-model"])
                .env("XAI_API_KEY", "dummy")
                .reliable_output()
                .expect("run grok");
            record(
                &mut log,
                &format!("grok {version} goal={goal:?}"),
                &text(&output),
            );
            let bodies = all_bodies(&endpoint);
            record(&mut log, "grok requests", &bodies);
            assert!(!bodies.is_empty(), "grok sent a model request");
            goal_plan_seen.push(bodies.contains("goal/plan-"));
        }
        assert_eq!(
            goal_plan_seen,
            vec![true, false],
            "goal mode runs by default and is off with goal = false"
        );
        observed.push(format!("grok {version}: goal = false turns /goal mode off"));
    }

    // ---- MiniMax Code `prompt-mode = "coding"`: the coding system prompt.
    if let Some((program, version)) = installed(
        "mcode",
        AgentSoftware::MinimaxCode,
        "agents.minimax-code.prompt-mode",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user("[agent-config.agents.minimax-code]\nprompt-mode = \"coding\"\n"),
            AgentSoftware::MinimaxCode,
            &version,
        );
        assert_delivered(
            &plan,
            "agent-config.agents.minimax-code.prompt-mode",
            &mut log,
        );
        let endpoint = ModelEndpoint::start(Answer::Error, session.workspace.clone());
        // The launcher's `custom_provider` (crates/ah-agents/src/minimax_code.rs).
        std::fs::write(
            session.home.join(".minimax/config.yaml"),
            format!(
                "dataContribution:\n  enabled: false\ncustom_provider:\n  agent-harbor:\n    name: agent-harbor\n    kind: custom\n    enabled: true\n    api: anthropic-messages\n    options:\n      baseURL: {}\n      authMode: api-key\n      apiKey: dummy-key\n    models:\n      ahtest-model: {{}}\ndefaultModel: custom_provider:agent-harbor/ahtest-model\n",
                endpoint.url()
            ),
        )
        .unwrap();
        let output = session
            .command(&program, &plan)
            .env("USERPROFILE", &session.home)
            .arg("exec")
            .args(&plan.delivery.launch_args)
            .arg("hi")
            .reliable_output()
            .expect("run mcode");
        record(&mut log, &format!("mcode {version}"), &text(&output));
        let systems: Vec<String> = endpoint
            .bodies()
            .iter()
            .filter_map(|(_, body)| body["system"][0]["text"].as_str().map(str::to_string))
            .collect();
        record(&mut log, "mcode system prompts", &format!("{systems:#?}"));
        assert!(
            systems
                .iter()
                .any(|system| system.contains("You help users with software engineering tasks")),
            "the coding prompt reaches the model request"
        );
        observed.push(format!("mcode {version}: prompt-mode in the model request"));
    }

    // ---- Amp: a native leaf (`amp.permissions`) in Amp's own resolved
    // permissions.
    if let Some((program, version)) =
        installed("amp", AgentSoftware::Amp, "agents.amp.native", &mut missing)
    {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user(
                "[agent-config.agents.amp.native]\n\"amp.permissions\" = [{ tool = \"shell_command\", matches = { cmd = \"echo ah-native-*\" }, action = \"reject\" }]\n",
            ),
            AgentSoftware::Amp,
            &version,
        );
        assert_delivered(
            &plan,
            "agent-config.agents.amp.native.\"amp.permissions\"",
            &mut log,
        );
        let _delivered = plan.deliver().expect("delivery");
        let output = session
            .command(&program, &plan)
            .args(&plan.delivery.launch_args)
            .args([
                "permissions",
                "test",
                "shell_command",
                "--cmd",
                "echo ah-native-x",
                "--json",
            ])
            .env("AMP_API_KEY", "dummy-key")
            .reliable_output()
            .expect("run amp");
        record(&mut log, &format!("amp {version}"), &text(&output));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("\"reject\""),
            "Amp's own permission check applies the leaf"
        );
        observed.push(format!("amp {version}: native amp.permissions in effect"));
    }

    // ---- Muse: a native leaf (`run.subagent_delegation_mode`) with its
    // offline echo provider.
    if let Some((program, version)) = installed(
        "muse",
        AgentSoftware::Muse,
        "agents.muse.native",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user(
                "[agent-config.agents.muse.native]\nrun = { subagent_delegation_mode = \"off\" }\n",
            ),
            AgentSoftware::Muse,
            &version,
        );
        assert_delivered(
            &plan,
            "agent-config.agents.muse.native.run.subagent_delegation_mode",
            &mut log,
        );
        let output = session
            .command(&program, &plan)
            .args(["exec", "--provider", "echo"])
            .args(&plan.delivery.launch_args)
            .arg("hi")
            .reliable_output()
            .expect("run muse");
        record(&mut log, &format!("muse {version}"), &text(&output));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("Agent delegation: off"),
            "Muse runs with the leaf's delegation mode"
        );
        observed.push(format!(
            "muse {version}: native run.subagent_delegation_mode in effect"
        ));
    }

    // ---- Copilot CLI `start-mode = "autopilot"`: the autopilot block in the
    // model request. Its BYOK provider (`COPILOT_PROVIDER_BASE_URL`) needs no
    // GitHub login.
    if let Some((program, version)) = installed(
        "copilot",
        AgentSoftware::Copilot,
        "agents.copilot.start-mode",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user("[agent-config.agents.copilot]\nstart-mode = \"autopilot\"\n"),
            AgentSoftware::Copilot,
            &version,
        );
        assert_delivered(&plan, "agent-config.agents.copilot.start-mode", &mut log);
        let _delivered = plan.deliver().expect("delivery");
        let endpoint = ModelEndpoint::start(Answer::Error, session.workspace.clone());
        let output = session
            .command(&program, &plan)
            .args(["-p", "hi", "--allow-all-tools"])
            .args(&plan.delivery.launch_args)
            .env("COPILOT_HOME", session.home.join(".copilot"))
            .env(
                "COPILOT_PROVIDER_BASE_URL",
                format!("{}/v1", endpoint.url()),
            )
            .env("COPILOT_PROVIDER_API_KEY", "dummy")
            .env("COPILOT_MODEL", "gpt-4.1")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("COPILOT_GITHUB_TOKEN")
            .reliable_output()
            .expect("run copilot");
        record(&mut log, &format!("copilot {version}"), &text(&output));
        assert!(
            all_bodies(&endpoint).contains("<autopilot_mode>"),
            "autopilot mode reaches the model request"
        );
        observed.push(format!(
            "copilot {version}: start-mode in the model request"
        ));
    }

    // ---- Goose `builtin-extensions = ["memory"]`: the memory tools offered
    // to the model.
    if let Some((program, version)) = installed(
        "goose",
        AgentSoftware::Goose,
        "agents.goose.builtin-extensions",
        &mut missing,
    ) {
        let session = Session::new();
        let plan = session.plan(
            &resolve_user("[agent-config.agents.goose]\nbuiltin-extensions = [\"memory\"]\n"),
            AgentSoftware::Goose,
            &version,
        );
        assert_delivered(
            &plan,
            "agent-config.agents.goose.builtin-extensions",
            &mut log,
        );
        let endpoint = ModelEndpoint::start(Answer::Error, session.workspace.clone());
        let output = session
            .command(&program, &plan)
            .args(["run", "--no-session", "--no-profile"])
            .args(&plan.delivery.launch_args)
            .args(["-t", "hi"])
            .env("GOOSE_DISABLE_KEYRING", "1")
            .env("GOOSE_PROVIDER", "openai")
            .env("GOOSE_MODEL", "gpt-4o")
            .env("OPENAI_HOST", endpoint.url())
            .env("OPENAI_API_KEY", "dummy")
            .reliable_output()
            .expect("run goose");
        record(&mut log, &format!("goose {version}"), &text(&output));
        assert!(
            all_bodies(&endpoint).contains("memory__remember_memory"),
            "the memory extension's tools reach the model request"
        );
        observed.push(format!(
            "goose {version}: builtin-extensions in the model request"
        ));
    }

    record(&mut log, "observed", &observed.join("\n"));
    if !missing.is_empty() {
        let reason = missing.join("; ");
        if std::env::var_os(REQUIRE_REAL_AGENTS_ENV).is_some() {
            panic!(
                "{REQUIRE_REAL_AGENTS_ENV} is set and a row cannot be observed: {reason}; observed: {observed:?}"
            );
        }
        for skip in &missing {
            let agent = skip.split(':').next().unwrap_or(skip);
            ci_skip_tracker::record_skipped_test(
                &format!("sac_m12_agent_specific_value_in_effect[{agent}]"),
                skip,
            );
        }
        eprintln!("SAC-M12 real-agent test skipped rows: {reason}; observed: {observed:?}");
    }
}
