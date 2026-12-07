// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Connector Tool Gateway end to end, through the `ah` binary
//! (`specs/Department-SaaS-Connectors.md` §"Read-Only Default vs. Write-Gated
//! Tool Policies", milestone M3).
//!
//! An agent's MCP client talks to `ah extensions connector-gateway`, which runs
//! the connector's MCP server behind the policy of the installed
//! `stripe-finance` Extension. The REST server is the crate's real
//! `RestHarness` over a real database; `ah proposals` runs as a user would run
//! it, with `--server` naming the server and an isolated home.
//!
//! What is a stand-in, and why:
//!
//! - **The connector's stdio MCP server is a shell script** that logs every line
//!   it receives and answers each request. The claim under test is which calls
//!   reach it, so what matters is that it records them; a real connector is
//!   M4's.
//! - **The connector's HTTP endpoint is a [`StubMcpServer`]**: the place an
//!   approved call is executed against, recording every `tools/call` and
//!   honouring `Idempotency-Key`, so "executed exactly once" is read off the
//!   receiver, not off our own bookkeeping. No SaaS account or external network
//!   is involved.
//! - **The in-process server is advertised as the home's daemon** by a PID file
//!   written the way the daemon writes its own ([`advertise_as_local_daemon`]).
//!   `ah proposals` sends the approver credential only to the server this
//!   machine's daemon PID file names, and starting a real daemon in a test home
//!   would add a second server process without changing what is under test.
//! - **"Another server" is a one-request recording listener**
//!   ([`record_one_request`]): the claim is that the credential is never sent
//!   to a server other than the local daemon, which only a recorder of what
//!   arrives can show.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_extensions::test_support::{STRIPE_FINANCE_TOML, StubMcpServer};
use ah_process_output::ReliableOutput;
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::operation_registry::{
    ActionMethod, DEFAULT_MAX_RESPONSE_BYTES, RegisteredIntegrationAction,
};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use failure_log::FailureLog;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A stdio MCP server stand-in: log each line, answer each request with an
/// id: `initialize` with its capabilities, `tools/list` with every tier of
/// `stripe-finance` and one tool the policy does not classify
/// ([`STUB_LISTED_TOOLS`]), anything else with a tool result.
const STUB_STDIO_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$STUB_LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [ -n "$id" ]; then
    case "$line" in
      *'"method":"initialize"'*)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"stub-stripe","version":"0"}}}\n' "$id" ;;
      *'"method":"tools/list"'*)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[%s]}}\n' "$id" "$STUB_TOOLS" ;;
      *)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"the real server ran it"}],"isError":false}}\n' "$id" ;;
    esac
  fi
done
"#;

/// The tools the stand-in lists, each as it writes it: two read-only, one
/// write-gated, two forbidden and one no tier lists.
const STUB_LISTED_TOOLS: [&str; 6] = [
    r#"{"name":"stripe.payouts.create","description":"Pay out","inputSchema":{"type":"object"}}"#,
    r#"{"name":"stripe.balance.get","description":"Read the balance","inputSchema":{"type":"object"}}"#,
    r#"{"name":"stripe.customers.delete","description":"Not classified","inputSchema":{"type":"object"}}"#,
    r#"{"name":"stripe.refunds.create","description":"Refund a charge","inputSchema":{"type":"object","properties":{"amount_usd":{"type":"number"}}}}"#,
    r#"{"name":"stripe.accounts.delete","description":"Delete the account","inputSchema":{"type":"object"}}"#,
    r#"{"inputSchema":{"type":"object"},"description":"List invoices","name":"stripe.invoices.list"}"#,
];

struct Env {
    /// The test's own log (`target/test-logs/connector_gateway_cli/`): every
    /// `ah` run's status and output, and, when the test ends, the gateway's
    /// stderr, what the stdio stand-in received and what reached the
    /// connector's endpoint. Its path is printed only on failure.
    log: Mutex<FailureLog>,
    _home: tempfile::TempDir,
    home: PathBuf,
    workspace: tempfile::TempDir,
    scripts: tempfile::TempDir,
    stdio_log: PathBuf,
    /// Where each gateway the test starts appends its stderr.
    gateway_stderr: PathBuf,
    connector: StubMcpServer,
}

impl Env {
    /// Record one finished `ah` run in the test's log.
    fn record(&self, label: &str, output: &Output) {
        // A poisoned lock only means an earlier write panicked; the log is
        // still worth appending to.
        self.log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .output(label, output);
    }

    fn note(&self, text: &str) {
        self.log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).note(text);
    }
}

impl Drop for Env {
    /// Move what the test's child processes and stand-ins saw into the log
    /// before it closes (the log is dropped after this runs).
    fn drop(&mut self) {
        let gateway = std::fs::read_to_string(&self.gateway_stderr).unwrap_or_default();
        let received = std::fs::read_to_string(&self.stdio_log).unwrap_or_default();
        let calls = self.connector.calls();
        self.note(&format!("gateway stderr:\n{gateway}"));
        self.note(&format!("received by the stdio MCP stand-in:\n{received}"));
        self.note(&format!("calls at the connector's endpoint: {calls:#?}"));
    }
}

fn install_connector(home: &Path) {
    let dir = home.join("extensions").join("stripe-finance");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extension.toml"), STRIPE_FINANCE_TOML).unwrap();
}

/// An isolated home with the connector installed; `test` names the log file.
fn env(test: &str) -> Env {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path().to_path_buf();
    install_connector(&home);
    let scripts = tempfile::tempdir().unwrap();
    let script = scripts.path().join("stub-mcp.sh");
    std::fs::write(&script, STUB_STDIO_SERVER).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let env = Env {
        log: Mutex::new(FailureLog::new("connector_gateway_cli", test)),
        _home: home_dir,
        home,
        workspace: tempfile::tempdir().unwrap(),
        stdio_log: scripts.path().join("received.log"),
        gateway_stderr: scripts.path().join("gateway.stderr"),
        scripts,
        connector: StubMcpServer::start(),
    };
    env.note(&format!(
        "home: {}\nworkspace: {}\nconnector endpoint: {}",
        env.home.display(),
        env.workspace.path().display(),
        env.connector.url()
    ));
    env
}

async fn start_server(env: &Env) -> RestHarness {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        api_key: None,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            ..AcpConfig::default()
        },
        // The default connector proposal directory under `$AH_HOME`, where `ah proposals`
        // looks for the approver credential.
        connector_proposals_dir: Some(env.home.join("connector-proposals")),
        ..ServerConfig::default()
    };
    config.operations.integration_actions.insert(
        "stripe.refunds.create".to_string(),
        RegisteredIntegrationAction {
            url: url::Url::parse(&format!("{}/mcp", env.connector.url())).unwrap(),
            method: ActionMethod::Post,
            headers: Default::default(),
            bearer_token_env: None,
            idempotency_key_header: Some("Idempotency-Key".to_string()),
            idempotent: false,
            reconcile_url: None,
            timeout: Duration::from_secs(5),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            description: None,
            input_schema: None,
            output_schema: None,
        },
    );
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

/// The daemon PID file of the isolated home.
fn pid_file(env: &Env) -> PathBuf {
    env.home.join("daemon.pid")
}

/// Advertise the in-process server as this home's daemon, the way a running
/// daemon's PID file does: alive (this test process), its REST endpoint, and
/// the database beside which its connector proposal directory lives. `ah proposals` sends
/// the approver credential only to the server this file names.
fn advertise_as_local_daemon(env: &Env, server: &str) {
    let url = url::Url::parse(server).unwrap();
    let pid = ah_server::pidfile::DaemonPidFile {
        pid: std::process::id(),
        version: "test".to_string(),
        started_at: "2026-11-07T00:00:00Z".to_string(),
        control_sock: env.home.join("daemon.sock"),
        rest: Some(ah_server::pidfile::RestEndpoint {
            host: url.host_str().unwrap().to_string(),
            port: url.port().unwrap(),
        }),
        database: Some(env.home.join("daemon.sqlite")),
        ..Default::default()
    };
    ah_server::pidfile::write_pid_file_atomic(&pid_file(env), &pid).unwrap();
}

/// A one-request HTTP listener standing in for some other server: it records
/// the request head it receives and answers `404`. It is where a caller
/// would send the approver credential if it leaked it past this machine's
/// daemon, so only a recorder of what arrives can show that it did not.
fn record_one_request() -> (String, std::thread::JoinHandle<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let _ = stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        String::from_utf8_lossy(&head).into_owned()
    });
    (url, handle)
}

/// `ah <args> --server <server>` with an isolated home, as a user runs it.
fn ah(env: &Env, server: &str, args: &[&str]) -> Output {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .args(["--server", server])
        .env("HOME", &env.home)
        .env("AH_HOME", &env.home)
        .env("AH_DAEMON_DB_PATH", env.home.join("daemon.sqlite"))
        .env("AH_DAEMON_PID_FILE", pid_file(env))
        .env("XDG_CONFIG_HOME", env.home.join(".config"))
        .env("XDG_RUNTIME_DIR", &env.home)
        .reliable_output()
        .expect("run ah");
    env.record(&format!("ah {} --server {server}", args.join(" ")), &output);
    output
}

fn text(output: &Output) -> String {
    format!(
        "status {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// An agent's MCP session against `ah extensions connector-gateway`.
struct Agent {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

impl Agent {
    async fn start(env: &Env, server: &str) -> Self {
        Self::start_for(env, server, "session-e2e").await
    }

    /// The gateway for the session `session`.
    async fn start_for(env: &Env, server: &str, session: &str) -> Self {
        Self::start_with(env, server, session, &[], None).await
    }

    /// The gateway for the session `session`, with `flags` before the `--`
    /// and, when `grant` is set, the third-party grant marker
    /// (`AH_THIRD_PARTY_GRANT`) set to it in the gateway's environment. Without
    /// `grant` the marker is removed, so the test's own environment cannot
    /// decide the class.
    async fn start_with(
        env: &Env,
        server: &str,
        session: &str,
        flags: &[&str],
        grant: Option<&str>,
    ) -> Self {
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&env.gateway_stderr)
            .expect("open the gateway's stderr file");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args([
                "extensions",
                "connector-gateway",
                "--extension",
                "stripe-finance",
            ])
            .args(["--session", session, "--server", server])
            .args(flags)
            .arg("--")
            .arg(env.scripts.path().join("stub-mcp.sh"))
            .env("HOME", &env.home)
            .env("AH_HOME", &env.home)
            .env("AH_DAEMON_DB_PATH", env.home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", pid_file(env))
            .env("XDG_CONFIG_HOME", env.home.join(".config"))
            .env("XDG_RUNTIME_DIR", &env.home)
            .env("STUB_LOG", &env.stdio_log)
            .env("STUB_TOOLS", STUB_LISTED_TOOLS.join(","))
            // The call log goes to the session's directory under `$AH_HOME`.
            .env_remove("AH_SESSION_STATE_DIR")
            .env_remove("AH_THIRD_PARTY_GRANT");
        if let Some(grant) = grant {
            command.env("AH_THIRD_PARTY_GRANT", grant);
        }
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true)
            .spawn()
            .expect("spawn the gateway");
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            stdin,
            lines,
        }
    }

    /// Send one `tools/call` and read the one reply.
    async fn call(&mut self, id: u64, tool: &str, arguments: Value) -> Value {
        let request = json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        });
        let line = self.request(&request).await;
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("not JSON ({err}): {line}"))
    }

    /// Send one message and read the one reply line, as the gateway wrote it.
    async fn request(&mut self, message: &Value) -> String {
        self.stdin.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), self.lines.next_line())
            .await
            .expect("the gateway answered in time")
            .expect("readable")
            .expect("a reply line")
    }

    async fn finish(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
    }
}

fn received_by_the_server(env: &Env) -> Vec<Value> {
    std::fs::read_to_string(&env.stdio_log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("the stub logged JSON"))
        .collect()
}

/// A read-only call reaches the connector's MCP server; a forbidden and an
/// unclassified one never do; a write-gated one is held and never does. The
/// held refund is then listed, shown, approved with `ah proposals approve`,
/// executed against the connector's endpoint exactly once with its receipt in
/// the artifact, and a replay is refused.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/CLI/proposals.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn e2e_gateway_holds_write_calls_and_proposals_approve_runs_them_once() {
    let env = env("e2e_gateway_holds_write_calls_and_proposals_approve_runs_them_once");
    // The in-process server reads the Extension store from `$AH_HOME`.
    let previous = std::env::var_os("AH_HOME");
    unsafe { std::env::set_var("AH_HOME", &env.home) };
    let harness = start_server(&env).await;
    let server = harness.rest_url.clone();
    advertise_as_local_daemon(&env, &server);
    // The agent's session, registered with the server as a launch registers
    // it with the daemon: the server takes the proposal's workspace from this
    // record, never from the gateway (operator decision B).
    let mut session =
        ah_local_db::SessionRecord::new("session-e2e", "running", "2026-11-08T00:00:00Z");
    session.workspace_path = Some(env.workspace.path().to_string_lossy().into_owned());
    ah_local_db::SessionStore::for_database(&harness.db, &ah_local_db::TenantContext::default())
        .insert(&session)
        .await
        .expect("session row");
    // The server created its proposal directory and approver credential when it started,
    // before any request: no request is what creates them.
    let token_file = env.home.join("connector-proposals").join("approver.token");
    assert!(token_file.is_file(), "the credential exists at startup");
    let token = std::fs::read_to_string(&token_file).unwrap();

    let mut agent = Agent::start(&env, &server).await;

    // Read-only: the real server answered.
    let read = agent.call(1, "stripe.balance.get", json!({})).await;
    assert_eq!(
        read["result"]["content"][0]["text"], "the real server ran it",
        "{read}"
    );

    // Forbidden and unclassified: refused by the gateway.
    for (id, tool) in [
        (2, "stripe.payouts.create"),
        (3, "stripe.accounts.delete"),
        (4, "stripe.mystery"),
    ] {
        let refused = agent.call(id, tool, json!({ "amount": 1 })).await;
        assert_eq!(refused["id"], id);
        assert_eq!(refused["result"]["isError"], true, "{tool}: {refused}");
    }

    // Write-gated: held, the structured answer comes back, the server never sees it.
    let held = agent
        .call(
            5,
            "stripe.refunds.create",
            json!({ "amount_usd": 150, "charge": "ch_e2e" }),
        )
        .await;
    assert_eq!(held["result"]["isError"], false, "{held}");
    let queued = &held["result"]["structuredContent"];
    assert_eq!(queued["status"], "proposal_queued");
    let id = queued["proposal_id"].as_str().expect("a proposal id").to_string();
    let artifact = env.workspace.path().join(queued["artifact_path"].as_str().unwrap());
    assert!(
        artifact.is_file(),
        "the artifact exists in the workspace: {artifact:?}"
    );

    let seen = received_by_the_server(&env);
    assert_eq!(
        seen.len(),
        1,
        "only the read-only call reached the connector's MCP server: {seen:?}"
    );
    assert_eq!(seen[0]["params"]["name"], "stripe.balance.get");
    assert!(
        env.connector.calls().is_empty(),
        "nothing reached the connector's endpoint yet"
    );
    agent.finish().await;

    // The proposal is listed, filterable and shown.
    let listed = ah(&env, &server, &["proposals", "list"]);
    assert!(listed.status.success(), "{}", text(&listed));
    let stdout = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(
        stdout.contains(&id) && stdout.contains("pending") && stdout.contains("150.00"),
        "{stdout}"
    );
    let json_list = ah(
        &env,
        &server,
        &[
            "proposals",
            "list",
            "--department",
            "finance",
            "--status",
            "pending",
            "--json",
        ],
    );
    let rows: Value = serde_json::from_slice(&json_list.stdout).expect("a JSON array");
    assert_eq!(
        rows.as_array().map(Vec::len),
        Some(1),
        "{}",
        text(&json_list)
    );
    assert_eq!(rows[0]["id"], id.as_str());
    let none = ah(
        &env,
        &server,
        &["proposals", "list", "--department", "legal", "--json"],
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&none.stdout).unwrap(),
        json!([])
    );
    let shown = ah(&env, &server, &["proposals", "show", &id]);
    assert!(shown.status.success(), "{}", text(&shown));
    let shown_text = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(
        shown_text.contains("stripe.refunds.create")
            && shown_text.contains("\"charge\": \"ch_e2e\""),
        "{shown_text}"
    );
    assert!(
        env.connector.calls().is_empty(),
        "listing and showing run nothing"
    );

    // An agent that reaches the daemon unauthenticated, but cannot read the
    // sandbox-hidden connector proposal directory (modelled by a home without the owner's
    // credential), cannot approve or reject: nothing runs.
    let stranger = tempfile::tempdir().unwrap();
    for verb in [
        ["approve"].as_slice(),
        ["reject", "--note", "no"].as_slice(),
    ] {
        let refused = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
            .arg("proposals")
            .arg(verb[0])
            .arg(&id)
            .args(&verb[1..])
            .args(["--server", &server])
            .env("HOME", stranger.path())
            .env("AH_HOME", stranger.path())
            .env("AH_DAEMON_DB_PATH", stranger.path().join("daemon.sqlite"))
            .env("XDG_CONFIG_HOME", stranger.path().join(".config"))
            .env("XDG_RUNTIME_DIR", stranger.path())
            .reliable_output()
            .expect("run ah");
        env.record(
            &format!("ah proposals {} {id} (stranger's home)", verb.join(" ")),
            &refused,
        );
        assert!(!refused.status.success(), "{}", text(&refused));
        assert!(
            text(&refused).contains("approver credential"),
            "{}",
            text(&refused)
        );
    }
    assert!(
        env.connector.calls().is_empty(),
        "a refused decision runs nothing"
    );

    // The owner's own `ah proposals approve` sends the credential only to
    // this machine's daemon: aimed at another server, it is not sent.
    let (elsewhere, received) = record_one_request();
    let leaked = ah(&env, &elsewhere, &["proposals", "approve", &id]);
    assert!(!leaked.status.success(), "{}", text(&leaked));
    let head = received.join().unwrap();
    assert!(head.starts_with("POST "), "{head}");
    assert!(
        !head.to_ascii_lowercase().contains("x-ah-proposal-approver")
            && !head.contains(token.trim()),
        "the credential went to another server: {head}"
    );

    // Approve: the held call runs once against the connector's endpoint.
    let approved = ah(
        &env,
        &server,
        &[
            "proposals",
            "approve",
            &id,
            "--note",
            "checked against ch_e2e",
        ],
    );
    assert!(approved.status.success(), "{}", text(&approved));
    let approved_text = String::from_utf8_lossy(&approved.stdout).into_owned();
    assert!(
        approved_text.contains("effect_performed") && approved_text.contains(&id),
        "{approved_text}"
    );
    let calls = env.connector.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].tool, "stripe.refunds.create");
    assert_eq!(
        calls[0].arguments,
        json!({ "amount_usd": 150, "charge": "ch_e2e" })
    );
    assert_eq!(calls[0].idempotency_key.as_deref(), Some(id.as_str()));
    assert_eq!(env.connector.effect_count(), 1);
    let artifact_text = std::fs::read_to_string(&artifact).unwrap();
    assert!(
        artifact_text.contains("## Execution receipt")
            && artifact_text.contains(&format!("`{id}`")),
        "{artifact_text}"
    );

    // A duplicate replay is refused and does nothing; reject after approve too.
    let again = ah(&env, &server, &["proposals", "approve", &id]);
    assert!(!again.status.success(), "{}", text(&again));
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("already executed"),
        "{}",
        text(&again)
    );
    let late = ah(
        &env,
        &server,
        &["proposals", "reject", &id, "--note", "too late"],
    );
    assert!(!late.status.success());
    assert_eq!(env.connector.calls().len(), 1);
    let status = ah(
        &env,
        &server,
        &["proposals", "list", "--status", "approved"],
    );
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("approved/executed"),
        "{}",
        text(&status)
    );

    // Rejecting needs a reason (clap refuses before any request).
    let no_reason = ah(&env, &server, &["proposals", "reject", &id]);
    assert!(!no_reason.status.success());
    assert!(
        String::from_utf8_lossy(&no_reason.stderr).contains("--note"),
        "{}",
        text(&no_reason)
    );

    // A second proposal, rejected: it never runs.
    let mut agent = Agent::start(&env, &server).await;
    let second = agent.call(1, "stripe.refunds.create", json!({ "amount_usd": 20 })).await;
    let second_id = second["result"]["structuredContent"]["proposal_id"]
        .as_str()
        .unwrap()
        .to_string();
    agent.finish().await;
    let rejected = ah(
        &env,
        &server,
        &[
            "proposals",
            "reject",
            &second_id,
            "--note",
            "duplicate of ch_e2e",
        ],
    );
    assert!(rejected.status.success(), "{}", text(&rejected));
    assert_eq!(
        env.connector.calls().len(),
        1,
        "a rejected proposal never runs"
    );
    let after = ah(&env, &server, &["proposals", "show", &second_id]);
    assert!(
        String::from_utf8_lossy(&after.stdout).contains("rejected"),
        "{}",
        text(&after)
    );

    let _ = std::io::stderr().flush();
    harness.shutdown();
    match previous {
        Some(previous) => unsafe { std::env::set_var("AH_HOME", previous) },
        None => unsafe { std::env::remove_var("AH_HOME") },
    }
}

/// The `ah` binary end to end: an MCP session through `ah extensions
/// connector-gateway` initializes against the stand-in, `tools/list` lists
/// only the read-only and write-gated tools (each exactly as the stand-in
/// wrote it), and calling a listed-but-hidden tool is refused without reaching
/// the stand-in.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn e2e_gateway_tools_list_through_the_ah_binary_lists_only_callable_tools() {
    let env = env("e2e_gateway_tools_list_through_the_ah_binary_lists_only_callable_tools");
    // A real server for `--server`; nothing here holds a proposal.
    let harness = start_server(&env).await;
    let mut agent = Agent::start(&env, &harness.rest_url).await;

    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": { "name": "e2e-agent", "version": "0" } },
    });
    let initialized = agent.request(&initialize).await;
    env.note(&format!("initialize answer: {initialized}"));
    assert_eq!(
        initialized,
        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"stub-stripe","version":"0"}}}"#,
        "the initialize answer is relayed byte for byte"
    );
    agent
        .stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();

    let listed = agent
        .request(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .await;
    env.note(&format!("tools/list answer: {listed}"));
    let message: Value = serde_json::from_str(&listed).expect("a JSON answer");
    assert_eq!(message["id"], 2, "{listed}");
    let names: Vec<&str> = message["result"]["tools"]
        .as_array()
        .expect("result.tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(
        names,
        [
            "stripe.balance.get",
            "stripe.refunds.create",
            "stripe.invoices.list"
        ],
        "only the callable tools, in the stand-in's order: {listed}"
    );
    for kept in [
        STUB_LISTED_TOOLS[1],
        STUB_LISTED_TOOLS[3],
        STUB_LISTED_TOOLS[5],
    ] {
        assert!(
            listed.contains(kept),
            "{kept} is relayed as written: {listed}"
        );
    }
    for hidden in [
        "stripe.payouts.create",
        "stripe.customers.delete",
        "stripe.accounts.delete",
    ] {
        assert!(!listed.contains(hidden), "{hidden} is not listed: {listed}");
    }

    // A tool the stand-in listed but the gateway hid is still refused.
    for (id, tool) in [(3, "stripe.payouts.create"), (4, "stripe.customers.delete")] {
        let refused = agent.call(id, tool, json!({})).await;
        assert_eq!(refused["id"], id);
        assert_eq!(refused["result"]["isError"], true, "{tool}: {refused}");
    }
    agent.finish().await;

    let seen = received_by_the_server(&env);
    let methods: Vec<&str> = seen.iter().map(|m| m["method"].as_str().unwrap_or("")).collect();
    assert_eq!(
        methods,
        ["initialize", "notifications/initialized", "tools/list"],
        "no call reached the stand-in: {seen:?}"
    );
    harness.shutdown();
}

/// The gateway decides the reads from its session's effective capability
/// policy, read from the real server
/// (`GET /api/v1/sessions/{id}/capability-policy`; Department SaaS Connectors
/// § "How the gateway learns the effects"):
///
/// - under `standard` a read runs and is recorded once in the call log in the
///   session's state directory, with exactly the section's fields;
/// - for a session the server does not know the policy cannot be read, and
///   the read is refused without reaching the connector (fail closed).
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn e2e_gateway_reads_the_session_policy_logs_reads_and_fails_closed() {
    let env = env("e2e_gateway_reads_the_session_policy_logs_reads_and_fails_closed");
    let harness = start_server(&env).await;
    let session = ah_local_db::SessionRecord::new("session-e2e", "running", "2026-11-25T00:00:00Z");
    ah_local_db::SessionStore::for_database(&harness.db, &ah_local_db::TenantContext::default())
        .insert(&session)
        .await
        .expect("session row");

    let mut agent = Agent::start(&env, &harness.rest_url).await;
    let read = agent.call(1, "stripe.balance.get", json!({})).await;
    assert_eq!(
        read["result"]["content"][0]["text"], "the real server ran it",
        "{read}"
    );
    agent.finish().await;
    let log_path = env
        .home
        .join("connector-gateway")
        .join("session-e2e")
        .join("connector-calls.jsonl");
    let logged = std::fs::read_to_string(&log_path).expect("the call log");
    env.note(&format!("call log: {logged}"));
    let records: Vec<Value> =
        logged.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(records.len(), 1, "{logged}");
    let record = records[0].as_object().expect("an object");
    let mut fields: Vec<&str> = record.keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "capability",
            "context",
            "effect",
            "extension",
            "outcome",
            "policy_revision",
            "session",
            "tier",
            "time",
            "tool"
        ]
    );
    assert_eq!(record["session"], "session-e2e");
    assert_eq!(record["extension"], "stripe-finance");
    assert_eq!(record["tool"], "stripe.balance.get");
    // Its tool capability (Department SaaS Connectors § "Capability sets").
    assert_eq!(
        record["capability"],
        "payments.read.stripe_finance.stripe_balance_get"
    );
    assert_eq!(record["tier"], "read_only");
    assert_eq!(record["context"], "session");
    assert_eq!(record["effect"], "unattended");
    assert_eq!(record["policy_revision"], 0);
    assert_eq!(record["outcome"], "ok");

    // A session the server does not know: no copy, so no read.
    let mut stranger = Agent::start_for(&env, &harness.rest_url, "session-unknown").await;
    let refused = stranger.call(2, "stripe.balance.get", json!({})).await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("could not be read")),
        "{refused}"
    );
    stranger.finish().await;
    let calls: Vec<Value> = received_by_the_server(&env)
        .into_iter()
        .filter(|message| message["method"] == "tools/call")
        .collect();
    assert_eq!(calls.len(), 1, "only the unattended read ran: {calls:?}");

    harness.shutdown();
}

/// M8 slice C, through the `ah` binary and the real server: under a
/// third-party grant a connector tool call is held or refused, never run
/// unattended (platform Third-Party-Web-Integration.md § "Department SaaS
/// connector hosts through the out-of-uid broker", rule 10;
/// `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
/// connector hosts (M8)", item 7). Under the `standard` preset:
///
/// - with the grant marker in the gateway's environment, a read
///   (`unattended` by the preset) is refused naming the rule, and a write is
///   held as a proposal by the server; neither reaches the connector's server;
/// - with the launcher's `--session-trust-class third-party-no-store` and no
///   marker, the read is refused the same way;
/// - control: the same read in a trusted-local session runs.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn e2e_a_third_party_grant_refuses_connector_reads_and_holds_writes() {
    let env = env("e2e_a_third_party_grant_refuses_connector_reads_and_holds_writes");
    // The in-process server reads the Extension store from `$AH_HOME`.
    let previous = std::env::var_os("AH_HOME");
    unsafe { std::env::set_var("AH_HOME", &env.home) };
    let harness = start_server(&env).await;
    let server = harness.rest_url.clone();
    let mut session =
        ah_local_db::SessionRecord::new("session-e2e", "running", "2026-11-29T00:00:00Z");
    session.workspace_path = Some(env.workspace.path().to_string_lossy().into_owned());
    ah_local_db::SessionStore::for_database(&harness.db, &ah_local_db::TenantContext::default())
        .insert(&session)
        .await
        .expect("session row");

    let refused_by_rule_10 = |answer: &Value| {
        answer["result"]["isError"] == true
            && answer["result"]["content"][0]["text"].as_str().is_some_and(|text| {
                text.contains("not executed")
                    && text.contains("third-party grant")
                    && text.contains("rule 10")
            })
    };

    // The grant marker in the gateway's environment.
    let mut granted = Agent::start_with(&env, &server, "session-e2e", &[], Some("1")).await;
    let read = granted.call(1, "stripe.balance.get", json!({})).await;
    assert!(refused_by_rule_10(&read), "{read}");
    let held = granted
        .call(
            2,
            "stripe.refunds.create",
            json!({ "amount_usd": 40, "charge": "ch_grant" }),
        )
        .await;
    assert_eq!(held["result"]["isError"], false, "{held}");
    assert_eq!(
        held["result"]["structuredContent"]["status"], "proposal_queued",
        "{held}"
    );
    granted.finish().await;

    // The launcher's flag, with no marker.
    let mut flagged = Agent::start_with(
        &env,
        &server,
        "session-e2e",
        &["--session-trust-class", "third-party-no-store"],
        None,
    )
    .await;
    let read = flagged.call(3, "stripe.invoices.list", json!({ "limit": 1 })).await;
    assert!(refused_by_rule_10(&read), "{read}");
    flagged.finish().await;

    let calls: Vec<Value> = received_by_the_server(&env)
        .into_iter()
        .filter(|message| message["method"] == "tools/call")
        .collect();
    assert!(
        calls.is_empty(),
        "no call under the grant reached the connector's server: {calls:?}"
    );

    // Control: a trusted-local session's read runs.
    let mut trusted = Agent::start_with(&env, &server, "session-e2e", &[], None).await;
    let read = trusted.call(4, "stripe.balance.get", json!({})).await;
    assert_eq!(
        read["result"]["content"][0]["text"], "the real server ran it",
        "{read}"
    );
    trusted.finish().await;
    let calls: Vec<Value> = received_by_the_server(&env)
        .into_iter()
        .filter(|message| message["method"] == "tools/call")
        .collect();
    assert_eq!(calls.len(), 1, "only the trusted-local read ran: {calls:?}");
    assert_eq!(calls[0]["params"]["name"], "stripe.balance.get");
    assert!(
        env.connector.calls().is_empty(),
        "nothing reached the connector's endpoint"
    );

    harness.shutdown();
    match previous {
        Some(previous) => unsafe { std::env::set_var("AH_HOME", previous) },
        None => unsafe { std::env::remove_var("AH_HOME") },
    }
}

/// A gateway for a connector that is not installed refuses to start rather than
/// passing every call through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gateway_refuses_to_start_without_a_connector_policy() {
    let env = env("the_gateway_refuses_to_start_without_a_connector_policy");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args([
            "extensions",
            "connector-gateway",
            "--extension",
            "no-such-connector",
            "--session",
            "session-e2e",
            "--",
        ])
        .arg("true")
        .env("HOME", &env.home)
        .env("AH_HOME", &env.home)
        .env("AH_DAEMON_DB_PATH", env.home.join("daemon.sqlite"))
        .env("XDG_CONFIG_HOME", env.home.join(".config"))
        .env("XDG_RUNTIME_DIR", &env.home)
        .reliable_output()
        .expect("run ah");
    env.record(
        "ah extensions connector-gateway --extension no-such-connector -- true",
        &output,
    );
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no-such-connector"),
        "{}",
        text(&output)
    );
}

/// `specs/Department-SaaS-Connectors.md` § "Every connector call has a
/// session", item 2: the gateway refuses to start without a non-blank
/// `--session`. It exits with an error naming the connector before it starts
/// the connector's server, so nothing can be forwarded: the stand-in server,
/// which records every start, never runs. Omitting the flag, an empty value
/// and a blank one are each refused.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[test]
fn the_gateway_refuses_to_start_without_a_session_naming_the_connector() {
    let env = env("the_gateway_refuses_to_start_without_a_session_naming_the_connector");
    let started = env.scripts.path().join("started.log");
    let server = env.scripts.path().join("recording-server.sh");
    write_script(
        &server,
        "#!/bin/sh\nprintf 'started\\n' >> \"$SERVER_LOG\"\ncat >/dev/null\n",
    );
    for session in [None, Some(""), Some("   ")] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command.args([
            "extensions",
            "connector-gateway",
            "--extension",
            "stripe-finance",
        ]);
        if let Some(session) = session {
            command.args(["--session", session]);
        }
        let output = command
            // Never reached: the refusal comes first. Naming a server keeps
            // the gateway from starting a daemon in the test home.
            .args(["--server", "http://127.0.0.1:9", "--"])
            .arg(&server)
            .env("SERVER_LOG", &started)
            .env("HOME", &env.home)
            .env("AH_HOME", &env.home)
            .env("AH_DAEMON_DB_PATH", env.home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", pid_file(&env))
            .env("XDG_CONFIG_HOME", env.home.join(".config"))
            .env("XDG_RUNTIME_DIR", &env.home)
            .env_remove("AH_SESSION_ID")
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run ah");
        env.record(
            &format!(
                "ah extensions connector-gateway --extension stripe-finance, session {session:?}"
            ),
            &output,
        );
        assert!(!output.status.success(), "{session:?}: {}", text(&output));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("stripe-finance") && stderr.contains("--session"),
            "{session:?}: the refusal names the connector and the flag: {}",
            text(&output)
        );
        assert!(
            !started.exists(),
            "{session:?}: the connector's server never started: {}",
            std::fs::read_to_string(&started).unwrap_or_default()
        );
    }
}

/// A stand-in connector server for the decision-S tests: it appends
/// `<label> <argv...>` to `$SERVER_LOG` and exits, so the log says which file
/// the gateway started. The tests only ask which program ran, not what it
/// serves.
fn server_script(label: &str) -> String {
    format!("#!/bin/sh\nprintf '%s %s\\n' '{label}' \"$*\" >> \"$SERVER_LOG\"\n")
}

/// Write an executable script.
fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A copy of the `ah` under test in a directory of its own, so the test
/// decides what lies beside it (the build's own `target/debug/` may hold an
/// `ah-mcp-connector` from another test). A hard link when the file system
/// allows one (`CARGO_TARGET_TMPDIR` is inside the target directory), else a
/// copy; `current_exe` reports the linked path, not the original.
struct InstalledAh {
    _root: tempfile::TempDir,
    bin: PathBuf,
    path_dir: PathBuf,
    log: PathBuf,
}

impl InstalledAh {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("decision-s-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let bin = root.path().join("bin");
        let path_dir = root.path().join("on-path");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();
        let ah = bin.join("ah");
        if std::fs::hard_link(env!("CARGO_BIN_EXE_ah"), &ah).is_err() {
            std::fs::copy(env!("CARGO_BIN_EXE_ah"), &ah).unwrap();
        }
        // The impostor a workspace-controlled PATH entry could plant.
        write_script(&path_dir.join("ah-mcp-connector"), &server_script("path"));
        let log = root.path().join("server.log");
        Self {
            bin,
            path_dir,
            log,
            _root: root,
        }
    }

    /// Ship the connector server beside this `ah`.
    fn ship_server_beside_ah(&self) {
        write_script(&self.bin.join("ah-mcp-connector"), &server_script("beside"));
    }

    /// `ah extensions connector-gateway --extension <extension> -- <command>`
    /// with an agent that sends nothing, the impostor first on `PATH`.
    fn gateway(&self, env: &Env, extension: &str, command: &[&str]) -> Output {
        self.gateway_with_env(env, extension, command, &[])
    }

    /// [`Self::gateway`], with `extra` added to the gateway's own environment.
    fn gateway_with_env(
        &self,
        env: &Env,
        extension: &str,
        command: &[&str],
        extra: &[(&str, &str)],
    ) -> Output {
        let path = format!(
            "{}:{}",
            self.path_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = std::process::Command::new(self.bin.join("ah"))
            .args(["extensions", "connector-gateway", "--extension", extension])
            .args(["--session", "session-decision-s"])
            // Nothing is held, so the server is never reached; naming one keeps
            // the gateway from starting a daemon in the test home.
            .args(["--server", "http://127.0.0.1:9", "--"])
            .args(command)
            .env("PATH", path)
            .env("SERVER_LOG", &self.log)
            .env("HOME", &env.home)
            .env("AH_HOME", &env.home)
            .env("AH_DAEMON_DB_PATH", env.home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", pid_file(env))
            .env("XDG_CONFIG_HOME", env.home.join(".config"))
            .env("XDG_RUNTIME_DIR", &env.home)
            .envs(extra.iter().copied())
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run ah");
        env.record(
            &format!(
                "{} extensions connector-gateway --extension {extension} -- {}",
                self.bin.join("ah").display(),
                command.join(" ")
            ),
            &output,
        );
        output
    }

    /// The servers that ran, one `<label> <args>` line each.
    fn started(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// Decision S: a built-in connector's bare `ah-mcp-connector` runs only from
/// beside `ah`. With no server there the gateway refuses to start, naming the
/// connector and the path it looked for, although an `ah-mcp-connector` is on
/// `PATH`; once the server ships beside `ah`, that file runs and the one on
/// `PATH` never does.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[test]
fn a_builtin_connectors_server_runs_only_from_beside_ah() {
    let env = env("a_builtin_connectors_server_runs_only_from_beside_ah");
    let installed = InstalledAh::new();
    // `mercury-brex-treasury` is not installed in the test home, so it
    // resolves to the built-in Extension.
    let command = ["ah-mcp-connector", "mercury-brex", "--mode", "read-only"];

    let refused = installed.gateway(&env, "mercury-brex-treasury", &command);
    assert!(!refused.status.success(), "{}", text(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    // Beside the canonical path of `ah` (the target directory may itself be
    // reached through a link).
    let expected = std::fs::canonicalize(&installed.bin).unwrap().join("ah-mcp-connector");
    assert!(
        stderr.contains("mercury-brex-treasury")
            && stderr.contains("is not installed beside the `ah` executable")
            && stderr.contains(&expected.display().to_string()),
        "{}",
        text(&refused)
    );
    assert_eq!(
        installed.started(),
        Vec::<String>::new(),
        "no server ran, in particular not the one on PATH"
    );

    installed.ship_server_beside_ah();
    let ran = installed.gateway(&env, "mercury-brex-treasury", &command);
    assert!(ran.status.success(), "{}", text(&ran));
    assert_eq!(
        installed.started(),
        ["beside mercury-brex --mode read-only"],
        "the server beside ah ran with the declared arguments, and nothing from PATH"
    );
}

/// Department SaaS Connectors M4/M5 (approved execution): a connector server
/// behind the gateway never has `AH_CONNECTOR_APPROVED_CALL`, the variable
/// only the approved-call executor starts a server with, even when the
/// session's environment, which the gateway inherits, carries it (an operator
/// shell that exported it, a task's environment, an agent that set it for its
/// MCP servers). The stand-in server records the variable as it sees it.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[test]
fn the_gateway_never_passes_the_approved_call_variable_to_the_server() {
    let env = env("the_gateway_never_passes_the_approved_call_variable_to_the_server");
    let installed = InstalledAh::new();
    write_script(
        &installed.bin.join("ah-mcp-connector"),
        "#!/bin/sh\nprintf 'marker=%s\\n' \"${AH_CONNECTOR_APPROVED_CALL-unset}\" >> \"$SERVER_LOG\"\n",
    );
    let command = ["ah-mcp-connector", "mercury-brex", "--mode", "write-gated"];
    let ran = installed.gateway_with_env(
        &env,
        "mercury-brex-treasury",
        &command,
        &[(
            ah_extensions::approved_call::APPROVED_CALL_ENV,
            "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
        )],
    );
    assert!(ran.status.success(), "{}", text(&ran));
    assert_eq!(
        installed.started(),
        ["marker=unset"],
        "the server started without the approved-call variable"
    );
}

/// Decision S: an installed Extension's command keeps the ordinary
/// resolution, even when it is the bare `ah-mcp-connector` and a server ships
/// beside `ah`. The test home installs its own `stripe-finance`
/// ([`install_connector`]), which shadows the built-in of that name, so the
/// gateway treats it as a third-party Extension and the spawn finds the
/// program on `PATH`.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/Department-SaaS-Connectors.md
#[test]
fn an_installed_connectors_command_keeps_the_ordinary_resolution() {
    let env = env("an_installed_connectors_command_keeps_the_ordinary_resolution");
    let installed = InstalledAh::new();
    installed.ship_server_beside_ah();
    let ran = installed.gateway(
        &env,
        "stripe-finance",
        &["ah-mcp-connector", "stripe", "--mode", "read-only"],
    );
    assert!(ran.status.success(), "{}", text(&ran));
    assert_eq!(
        installed.started(),
        ["path stripe --mode read-only"],
        "the installed Extension's bare command was found on PATH"
    );
}

/// The stdio connector the server starts for an approved call (M7e): a
/// Python stand-in that logs every message to `$EXECUTOR_LOG` and answers
/// `initialize` and the call (the shell stand-in above answers numeric ids
/// only, and the executor's ids are the proposal id).
#[cfg(target_os = "linux")]
const EXECUTOR_STDIO_SERVER: &str = r#"
import json, os, sys
log = open(os.environ['EXECUTOR_LOG'], 'a')
for line in sys.stdin:
    log.write(line if line.endswith('\n') else line + '\n'); log.flush()
    message = json.loads(line)
    if 'id' not in message:
        continue
    if message.get('method') == 'initialize':
        result = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'm7e-stripe', 'version': '0'}}
    else:
        result = {'content': [{'type': 'text', 'text': 'refund re_m7e created'}], 'isError': False}
    sys.stdout.write(json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}) + '\n')
    sys.stdout.flush()
"#;

/// Department SaaS Connectors M7e, the `ah` binary end to end: a gateway
/// holds a refund; with no integration action registered, `ah proposals
/// approve` makes the server start the stdio connector its own store declares
/// (through the real `ah extensions connector-call`, in a fresh sandbox), run
/// the held call once with the proposal id as idempotency key, and append the
/// receipt to the artifact; a replay is refused and starts nothing.
///
/// The fixtures live on the home filesystem: the connector's sandbox shows
/// it, while its `/tmp` is private.
///
/// @tag department-saas-connectors
/// @tag cli
/// @spec specs/CLI/proposals.md
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn e2e_proposals_approve_executes_against_a_stdio_connector() {
    let base = std::env::var_os("AH_TEST_TMPDIR_BASE")
        .or_else(|| std::env::var_os("HOME"))
        .expect("a home filesystem for sandbox fixtures");
    let fixtures = tempfile::Builder::new().prefix(".m7e-cli-").tempdir_in(base).unwrap();
    let home = fixtures.path().join("h");
    let workspace = fixtures.path().join("workspace");
    let scripts = fixtures.path().join("scripts");
    for dir in [&home, &workspace, &scripts] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let executor_log = scripts.join("executor-received.log");
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file())
        .expect("python3 on PATH");
    let executor_server = scripts.join("stripe-executor-server");
    std::fs::write(
        &executor_server,
        format!("#!{}\n{EXECUTOR_STDIO_SERVER}", python.display()),
    )
    .unwrap();
    std::fs::set_permissions(
        &executor_server,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let stub = scripts.join("stub-mcp.sh");
    std::fs::write(&stub, STUB_STDIO_SERVER).unwrap();
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // The store's connector: the stand-in as its declared stdio server.
    let declared = "command = \"ah-mcp-connector\"\nargs = [\"stripe\"]";
    assert!(STRIPE_FINANCE_TOML.contains(declared));
    let manifest = STRIPE_FINANCE_TOML.replace(
        declared,
        &format!(
            "command = \"{}\"\nargs = []\nenv = {{ EXECUTOR_LOG = \"{}\" }}",
            executor_server.display(),
            executor_log.display()
        ),
    );
    let dir = home.join("extensions").join("stripe-finance");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extension.toml"), manifest).unwrap();

    let env = Env {
        log: Mutex::new(FailureLog::new(
            "connector_gateway_cli",
            "e2e_proposals_approve_executes_against_a_stdio_connector",
        )),
        _home: tempfile::tempdir().unwrap(),
        home: home.clone(),
        workspace: tempfile::TempDir::new_in(&workspace).unwrap(),
        stdio_log: scripts.join("received.log"),
        gateway_stderr: scripts.join("gateway.stderr"),
        scripts: tempfile::TempDir::new_in(&scripts).unwrap(),
        connector: StubMcpServer::start(),
    };
    // The agent's gateway runs the shell stand-in from `env.scripts`.
    std::fs::copy(&stub, env.scripts.path().join("stub-mcp.sh")).unwrap();
    env.note(&format!(
        "fixtures: {}\nexecutor stand-in: {}",
        fixtures.path().display(),
        executor_server.display()
    ));

    // The in-process server reads its store from `$AH_HOME`, starts the
    // connector with the `ah` named by `AH_BIN`, and the sandbox that `ah`
    // builds hides the proposal directory beside `AH_DAEMON_DB_PATH`.
    let saved: Vec<(&str, Option<std::ffi::OsString>)> = ["AH_HOME", "AH_BIN", "AH_DAEMON_DB_PATH"]
        .into_iter()
        .map(|name| (name, std::env::var_os(name)))
        .collect();
    unsafe {
        std::env::set_var("AH_HOME", &home);
        std::env::set_var("AH_BIN", env!("CARGO_BIN_EXE_ah"));
        std::env::set_var("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"));
    }
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        api_key: None,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            ..AcpConfig::default()
        },
        connector_proposals_dir: Some(home.join("connector-proposals")),
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let server = harness.rest_url.clone();
    advertise_as_local_daemon(&env, &server);
    let mut session =
        ah_local_db::SessionRecord::new("session-e2e", "running", "2026-11-20T00:00:00Z");
    session.workspace_path = Some(env.workspace.path().to_string_lossy().into_owned());
    ah_local_db::SessionStore::for_database(&harness.db, &ah_local_db::TenantContext::default())
        .insert(&session)
        .await
        .expect("session row");

    // The gateway holds the refund; the store's connector has not run.
    let mut agent = Agent::start(&env, &server).await;
    let held = agent
        .call(
            1,
            "stripe.refunds.create",
            json!({ "amount_usd": 64, "charge": "ch_m7e" }),
        )
        .await;
    agent.finish().await;
    let queued = &held["result"]["structuredContent"];
    assert_eq!(queued["status"], "proposal_queued", "{held}");
    let id = queued["proposal_id"].as_str().expect("a proposal id").to_string();
    let artifact = env.workspace.path().join(queued["artifact_path"].as_str().unwrap());
    assert!(!executor_log.exists(), "holding runs nothing");

    let approved = ah(&env, &server, &["proposals", "approve", &id]);
    env.note(&format!(
        "executor stand-in received:\n{}",
        std::fs::read_to_string(&executor_log).unwrap_or_default()
    ));
    assert!(approved.status.success(), "{}", text(&approved));
    assert!(
        String::from_utf8_lossy(&approved.stdout).contains("effect_performed"),
        "{}",
        text(&approved)
    );
    let received: Vec<Value> = std::fs::read_to_string(&executor_log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let calls: Vec<&Value> = received.iter().filter(|m| m["method"] == "tools/call").collect();
    assert_eq!(calls.len(), 1, "{received:#?}");
    assert_eq!(calls[0]["id"], id.as_str());
    assert_eq!(calls[0]["params"]["name"], "stripe.refunds.create");
    assert_eq!(
        calls[0]["params"]["arguments"],
        json!({ "amount_usd": 64, "charge": "ch_m7e" })
    );
    assert_eq!(
        calls[0]["params"]["_meta"]["agent-harbor.com/idempotency-key"],
        id.as_str()
    );
    assert!(
        env.connector.calls().is_empty(),
        "no integration action is registered, so nothing went over HTTP"
    );
    let artifact_text = std::fs::read_to_string(&artifact).unwrap();
    assert!(
        artifact_text.contains("## Execution receipt")
            && artifact_text.contains("`effect_performed`"),
        "{artifact_text}"
    );

    let again = ah(&env, &server, &["proposals", "approve", &id]);
    assert!(!again.status.success(), "{}", text(&again));
    let after: usize = std::fs::read_to_string(&executor_log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\"tools/call\""))
        .count();
    assert_eq!(after, 1, "a replay starts nothing");

    harness.shutdown();
    for (name, value) in saved {
        match value {
            Some(value) => unsafe { std::env::set_var(name, value) },
            None => unsafe { std::env::remove_var(name) },
        }
    }
}
