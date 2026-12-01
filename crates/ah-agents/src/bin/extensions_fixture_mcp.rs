// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic fixture **MCP server** for the Extras translation e2e proof (EX2).
//!
//! A minimal Model Context Protocol server over the **stdio** transport
//! (newline-delimited JSON-RPC 2.0) — no network, fully deterministic — that
//! advertises a single, stably-named tool
//! ([`FIXTURE_MCP_TOOL_NAME`](ah_agents::extensions_fixture::FIXTURE_MCP_TOOL_NAME)).
//! EX2b materializes this server as an Extra's MCP piece for a real agent and
//! asserts the tool surfaces in the proxy-captured LLM request `tools`.
//!
//! Supported methods: `initialize`, `tools/list`, `tools/call`, `ping`, and the
//! `notifications/initialized` notification. Anything else with an id gets a
//! JSON-RPC "method not found" error.

use std::io::{BufRead, Write};

use ah_agents::extensions_fixture::{
    FIXTURE_MCP_SERVER_NAME, FIXTURE_MCP_TOOL_NAME, fixture_mcp_tool_definition,
};
use serde_json::{Value as JsonValue, json};

fn main() {
    // EX4b credential-injection proof: when the launch injects an Extra
    // credential (e.g. the figma-pat → env `FIGMA_API_KEY`) into the agent's
    // process environment, the agent-spawned stdio MCP server inherits it. If
    // the MCP server is configured with `AH_EXTRAS_FIXTURE_ENV_DUMP=<path>` (set
    // via the Extra manifest's `[mcp_servers.env]`), record the observed value
    // of the credential env var to that path so the test can assert the secret
    // reached the agent sandbox (and only the sandbox). Purely additive and
    // gated on an env var EX2b never sets, so it is a no-op there.
    if let Ok(dump_path) = std::env::var("AH_EXTRAS_FIXTURE_ENV_DUMP") {
        let var = std::env::var("AH_EXTRAS_FIXTURE_CREDENTIAL_ENV")
            .unwrap_or_else(|_| "FIGMA_API_KEY".to_string());
        let value = std::env::var(&var).unwrap_or_default();
        let _ = std::fs::write(&dump_path, value);
    }

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<JsonValue>(trimmed) else {
            // Ignore unparseable input; a well-behaved client never sends it.
            continue;
        };

        let method = message.get("method").and_then(JsonValue::as_str).unwrap_or_default();
        let id = message.get("id").cloned();

        // Notifications (no id) are acknowledged silently.
        let Some(id) = id else {
            continue;
        };

        let response = match method {
            "initialize" => ok(
                id,
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": FIXTURE_MCP_SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ),
            "tools/list" => ok(id, json!({ "tools": [fixture_mcp_tool_definition()] })),
            "tools/call" => {
                let called =
                    message.get("params").and_then(|p| p.get("name")).and_then(JsonValue::as_str);
                if called == Some(FIXTURE_MCP_TOOL_NAME) {
                    let echo = message
                        .get("params")
                        .and_then(|p| p.get("arguments"))
                        .and_then(|a| a.get("echo"))
                        .and_then(JsonValue::as_str)
                        .unwrap_or("pong");
                    ok(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": echo }],
                            "isError": false
                        }),
                    )
                } else {
                    err(id, -32602, &format!("unknown tool: {called:?}"))
                }
            }
            "ping" => ok(id, json!({})),
            other => err(id, -32601, &format!("method not found: {other}")),
        };

        if writeln!(out, "{response}").is_err() {
            break;
        }
        if out.flush().is_err() {
            break;
        }
    }
}

fn ok(id: JsonValue, result: JsonValue) -> JsonValue {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: JsonValue, code: i64, message: &str) -> JsonValue {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}
