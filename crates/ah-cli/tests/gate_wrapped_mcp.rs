// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors M9, surface 3, through the `ah` binary: a
//! vendor's own stdio MCP server behind the real connector gateway
//! (`specs/Department-SaaS-Connectors.md`, "Surface 3: wrapped upstream MCP
//! servers").
//!
//! What is a stand-in, and why:
//!
//! - **The vendor's MCP server is a shell script** that logs every line it
//!   receives, lists the tools in `$STUB_TOOLS` and answers each call. The claims
//!   under test are which calls reach it and which tools the agent is shown, so
//!   what matters is that it records them and that a test can change what it
//!   lists between two gateway runs, the way a vendor release does.
//! - **The REST server is the crate's real `RestHarness`** over a real database,
//!   with the session registered as a launch registers it, so a held write is a
//!   real proposal.
//!
//! Nothing else is mocked: the Extension is a real manifest in a real store
//! directory, the gateway is the shipped binary.

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_extensions::gate_mcp::{tool_digest, tools_digest};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const STUB_STDIO_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$STUB_LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [ -n "$id" ]; then
    case "$line" in
      *'"method":"initialize"'*)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"vendor","version":"0"}}}\n' "$id" ;;
      *'"method":"tools/list"'*)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":%s}}\n' "$id" "$STUB_TOOLS" ;;
      *)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"the vendor server ran it"}],"isError":false}}\n' "$id" ;;
    esac
  fi
done
"#;

fn tool(name: &str, schema: Value) -> Value {
    json!({ "name": name, "description": format!("{name} of the vendor"), "inputSchema": schema })
}

/// The vendor's tools as installed: two the Extension maps, one it does not.
fn vendor_tools() -> Vec<Value> {
    vec![
        tool("list_invoices", json!({ "type": "object" })),
        tool(
            "create_refund",
            json!({ "type": "object", "properties": { "amount": { "type": "number" } } }),
        ),
        tool("delete_account", json!({ "type": "object" })),
    ]
}

/// The manifest of the wrapped connector, pinned to `vendor_tools()`.
fn manifest() -> String {
    let all = vendor_tools();
    let mapped = [all[0].clone(), all[1].clone()];
    format!(
        r#"
name = "acme-mcp"
version = "1.0.0"
description = "Acme billing through the vendor's own MCP server, gated."
categories = ["saas-connector", "gated-executor"]
gate_schema = 1

[[credentials]]
name = "acme-read-key"
service = "acme"
kind = "api_key"
scopes = ["read"]
inject_as = {{ env = "ACME_API_KEY" }}
auth = "bearer"

[[executor_credentials]]
name = "acme-write-key"
service = "acme"
kind = "api_key"
scopes = ["write"]
inject_as = {{ env = "ACME_WRITE_KEY" }}
auth = "bearer"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.acme.example"]
read_only_tools = [
  {{ tool = "acme.invoices.list", capability = "payments.read" }},
]
write_gated_tools = [
  {{ tool = "acme.refunds.create", capability = "payments.refund", amount_field = "$.amount", artifact_dir = "departments/finance/outbox/refunds", idempotent = true }},
]

[[mcp_servers]]
name = "acme-upstream"
type = "stdio"
command = "vendor-mcp"
tools_digest = "{list}"

[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "list_invoices"
operation = "acme.invoices.list"
schema_digest = "{one}"

[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "create_refund"
operation = "acme.refunds.create"
schema_digest = "{two}"
"#,
        list = tools_digest(&all[..]).unwrap(),
        one = tool_digest(&mapped[0]).unwrap(),
        two = tool_digest(&mapped[1]).unwrap(),
    )
}

struct Env {
    _home: tempfile::TempDir,
    home: PathBuf,
    workspace: tempfile::TempDir,
    scripts: tempfile::TempDir,
    stdio_log: PathBuf,
    gateway_stderr: PathBuf,
    /// The session's state directory, where the gateway keeps its call log and
    /// its drift record.
    state_dir: PathBuf,
}

fn env() -> Env {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path().to_path_buf();
    let dir = home.join("extensions").join("acme-mcp");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extension.toml"), manifest()).unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let script = scripts.path().join("vendor-mcp.sh");
    std::fs::write(&script, STUB_STDIO_SERVER).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    Env {
        _home: home_dir,
        home,
        workspace: tempfile::tempdir().unwrap(),
        stdio_log: scripts.path().join("received.log"),
        gateway_stderr: scripts.path().join("gateway.stderr"),
        state_dir: {
            let dir = scripts.path().join("state");
            std::fs::create_dir_all(&dir).unwrap();
            dir
        },
        scripts,
    }
}

async fn start_server(env: &Env) -> RestHarness {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        api_key: None,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            ..AcpConfig::default()
        },
        connector_proposals_dir: Some(env.home.join("connector-proposals")),
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

struct Agent {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: u64,
}

impl Agent {
    /// The gateway over the vendor's server, which lists `listed`.
    async fn start(env: &Env, server: &str, listed: &[Value]) -> Self {
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&env.gateway_stderr)
            .unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(["extensions", "connector-gateway", "--extension", "acme-mcp"])
            .args(["--session", "session-wrapped", "--server", server])
            .arg("--session-state-dir")
            .arg(&env.state_dir)
            .arg("--")
            .arg(env.scripts.path().join("vendor-mcp.sh"))
            .env("HOME", &env.home)
            .env("AH_HOME", &env.home)
            .env("AH_DAEMON_DB_PATH", env.home.join("daemon.sqlite"))
            .env("XDG_CONFIG_HOME", env.home.join(".config"))
            .env("XDG_RUNTIME_DIR", &env.home)
            .env("STUB_LOG", &env.stdio_log)
            .env("STUB_TOOLS", serde_json::to_string(listed).unwrap())
            .env_remove("AH_SESSION_STATE_DIR")
            .env_remove("AH_THIRD_PARTY_GRANT")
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
            next_id: 1,
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.stdin.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(30), self.lines.next_line())
            .await
            .expect("the gateway answered in time")
            .expect("readable")
            .expect("a reply line");
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("not JSON ({err}): {line}"))
    }

    async fn list(&mut self) -> Vec<String> {
        let reply = self.request("tools/list", json!({})).await;
        reply["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("a tool list: {reply}"))
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await
    }

    async fn finish(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
    }
}

fn received_calls(env: &Env) -> Vec<String> {
    std::fs::read_to_string(&env.stdio_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|m| m["method"] == "tools/call")
        .map(|m| m["params"]["name"].as_str().unwrap_or_default().to_string())
        .collect()
}

async fn register_session(env: &Env, harness: &RestHarness) {
    let mut session =
        ah_local_db::SessionRecord::new("session-wrapped", "running", "2026-12-06T00:00:00Z");
    session.workspace_path = Some(env.workspace.path().to_string_lossy().into_owned());
    ah_local_db::SessionStore::for_database(&harness.db, &ah_local_db::TenantContext::default())
        .insert(&session)
        .await
        .expect("session row");
}

/// The agent sees the vendor's tool names, minus the one nothing maps; the
/// unmapped tool is refused and never reaches the vendor; a call before the
/// first `tools/list` is refused; a read runs as the mapped operation; a write
/// is held as a proposal of the operation and the vendor never sees it.
///
/// @tag department-saas-connectors
/// @tag cli
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_wrapped_stdio_mcp_hides_unmapped_tools_and_holds_writes() {
    let env = env();
    let previous = std::env::var_os("AH_HOME");
    unsafe { std::env::set_var("AH_HOME", &env.home) };
    let harness = start_server(&env).await;
    register_session(&env, &harness).await;
    let server = harness.rest_url.clone();

    let mut agent = Agent::start(&env, &server, &vendor_tools()).await;
    // Nothing is known about the vendor's tools before the first list.
    let early = agent.call("list_invoices", json!({})).await;
    assert_eq!(early["result"]["isError"], true, "{early}");

    assert_eq!(agent.list().await, ["list_invoices", "create_refund"]);

    let read = agent.call("list_invoices", json!({})).await;
    assert_eq!(
        read["result"]["content"][0]["text"], "the vendor server ran it",
        "{read}"
    );
    let unmapped = agent.call("delete_account", json!({})).await;
    assert_eq!(unmapped["result"]["isError"], true, "{unmapped}");
    let held = agent.call("create_refund", json!({ "amount": 40, "charge": "ch_1" })).await;
    assert_eq!(held["result"]["isError"], false, "{held}");
    assert_eq!(
        held["result"]["structuredContent"]["status"], "proposal_queued",
        "{held}"
    );
    assert_eq!(
        received_calls(&env),
        ["list_invoices"],
        "only the mapped read reached the vendor's server"
    );
    agent.finish().await;
    unsafe {
        match previous {
            Some(value) => std::env::set_var("AH_HOME", value),
            None => std::env::remove_var("AH_HOME"),
        }
    }
}

/// After a vendor release changes `create_refund`'s schema and adds a tool, the
/// changed and the new tool are hidden and refused, the unchanged read keeps
/// working, and the drift is recorded once.
///
/// @tag department-saas-connectors
/// @tag cli
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_wrapped_stdio_mcp_digest_drift_is_unmapped() {
    let env = env();
    let previous = std::env::var_os("AH_HOME");
    unsafe { std::env::set_var("AH_HOME", &env.home) };
    let harness = start_server(&env).await;
    register_session(&env, &harness).await;
    let server = harness.rest_url.clone();

    let drifted = vec![
        vendor_tools()[0].clone(),
        tool(
            "create_refund",
            json!({ "type": "object", "properties": { "amount": { "type": "string" } } }),
        ),
        tool("export_everything", json!({ "type": "object" })),
    ];
    let mut agent = Agent::start(&env, &server, &drifted).await;
    assert_eq!(agent.list().await, ["list_invoices"]);
    // A second list does not report the same drift again.
    assert_eq!(agent.list().await, ["list_invoices"]);
    let read = agent.call("list_invoices", json!({})).await;
    assert_eq!(
        read["result"]["content"][0]["text"], "the vendor server ran it",
        "{read}"
    );
    for hidden in ["create_refund", "export_everything"] {
        let refused = agent.call(hidden, json!({ "amount": 1 })).await;
        assert_eq!(refused["result"]["isError"], true, "{hidden}: {refused}");
    }
    assert_eq!(received_calls(&env), ["list_invoices"]);
    agent.finish().await;
    // The drift is recorded once, beside the call log, in the session's state directory.
    let stderr =
        std::fs::read_to_string(env.state_dir.join("wrapped-tool-drift.jsonl")).unwrap_or_default();
    assert_eq!(
        stderr.lines().count(),
        1,
        "the drift is reported once:\n{stderr}"
    );
    assert!(
        stderr.contains("create_refund") && stderr.contains("export_everything"),
        "{stderr}"
    );
    unsafe {
        match previous {
            Some(value) => std::env::set_var("AH_HOME", value),
            None => std::env::remove_var("AH_HOME"),
        }
    }
}
