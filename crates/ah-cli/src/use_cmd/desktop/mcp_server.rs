// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MCP stdio server for desktop automation.
//!
//! Implements the Model Context Protocol (JSON-RPC 2.0 over stdio) so that
//! an MCP client can discover and invoke desktop automation tools.

use clap::Args;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Args, Clone, Debug)]
pub struct McpServerArgs {
    /// Session ID to target
    #[arg(long)]
    pub session: Option<String>,

    /// Appium endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,

    /// Speak MCP over stdio.
    ///
    /// Accepted and ignored: stdio is the only transport this server has, and
    /// the flag exists because every caller and every document already spells
    /// the invocation `ah desktop mcp-server --stdio`. Rejecting it turned the
    /// server into an immediate clap usage error with empty stdout, which reads
    /// exactly like "the MCP server produced no result" — see the M3.c
    /// CLI/MCP contract test, where that is precisely what it looked like.
    #[arg(long)]
    pub stdio: bool,
}

impl McpServerArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        let mut reader = BufReader::new(stdin);
        let mut writer = stdout;

        let mut line = String::new();
        loop {
            line.clear();
            let bytes_read = reader.read_line(&mut line).await?;
            if bytes_read == 0 {
                break; // EOF
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let request: JsonRpcRequest = match serde_json::from_str(trimmed) {
                Ok(req) => req,
                Err(e) => {
                    let error_response =
                        json_rpc_error(None, -32700, &format!("Parse error: {}", e));
                    writer.write_all(error_response.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                    writer.flush().await?;
                    continue;
                }
            };

            let response = self.handle_request(&request).await;
            if response.is_empty() {
                // Notifications produce no response.
                continue;
            }
            writer.write_all(response.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }

        Ok(())
    }

    async fn handle_request(&self, request: &JsonRpcRequest) -> String {
        match request.method.as_str() {
            "initialize" => self.handle_initialize(request),
            "notifications/initialized" => String::new(),
            "tools/list" => self.handle_tools_list(request),
            "tools/call" => self.handle_tools_call(request).await,
            _ if request.id.is_none() => {
                // Unknown notification — ignore per MCP spec.
                String::new()
            }
            _ => json_rpc_error(request.id.clone(), -32601, "Method not found"),
        }
    }

    fn handle_initialize(&self, request: &JsonRpcRequest) -> String {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": request.id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "ah-desktop-automation",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })
        .to_string()
    }

    fn handle_tools_list(&self, request: &JsonRpcRequest) -> String {
        let tools = super::mcp_tools::desktop_mcp_tools();
        let tool_list: Vec<serde_json::Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                })
            })
            .collect();

        serde_json::json!({
            "jsonrpc": "2.0",
            "id": request.id,
            "result": { "tools": tool_list }
        })
        .to_string()
    }

    async fn handle_tools_call(&self, request: &JsonRpcRequest) -> String {
        let params = request.params.as_ref();
        let tool_name = params.and_then(|p| p.get("name")).and_then(|n| n.as_str()).unwrap_or("");
        let arguments = params
            .and_then(|p| p.get("arguments"))
            .cloned()
            .unwrap_or(serde_json::Value::Object(Default::default()));

        let desktop_request =
            match super::mcp_tools::mcp_input_to_tool_request(tool_name, &arguments) {
                Ok(req) => req,
                Err(e) => {
                    return json_rpc_error(
                        request.id.clone(),
                        -32602,
                        &format!("Invalid params: {}", e),
                    );
                }
            };

        // Computer-Use M3.c: when an isolated executor session is selected the
        // request is *executed*, through the same `provider` functions the CLI
        // verbs call — which is what makes the CLI and MCP payloads identical by
        // construction rather than by hand. Without such a route the server
        // keeps its describe-only behaviour (the Appium executor integration for
        // current-user mode is tracked separately). See `super::mcp_exec`.
        let result_text = match super::mcp_exec::execute_tool(
            &desktop_request,
            self.session.as_deref(),
            &self.endpoint,
        )
        .await
        {
            Ok(Some(value)) => {
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
            }
            Ok(None) => {
                serde_json::to_string_pretty(&desktop_request).unwrap_or_else(|_| "{}".to_string())
            }
            // A failed automation call must surface as a JSON-RPC error. Falling
            // back to a description here would hand the client a plausible
            // looking success for something that never ran.
            Err(e) => {
                return json_rpc_error(
                    request.id.clone(),
                    -32603,
                    &format!("{tool_name} failed: {e:#}"),
                );
            }
        };

        serde_json::json!({
            "jsonrpc": "2.0",
            "id": request.id,
            "result": {
                "content": [{
                    "type": "text",
                    "text": result_text
                }]
            }
        })
        .to_string()
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    id: Option<serde_json::Value>,
    method: String,
    #[serde(default)]
    params: Option<serde_json::Value>,
}

fn json_rpc_error(id: Option<serde_json::Value>, code: i32, message: &str) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_documented_invocation_parses() {
        // `ah desktop mcp-server --stdio` is how every caller spells it,
        // including tests/computer-use/e2e_linux_mcp_roundtrip_matches_cli_tree_output.sh.
        // When the flag was not declared, clap refused the command and wrote
        // nothing to stdout — which is indistinguishable from an MCP server that
        // ran and produced no result.
        use clap::Parser;
        crate::on_ah_main_stack(move || {
            crate::Cli::try_parse_from(["ah", "desktop", "mcp-server", "--stdio"])
        })
        .expect("`ah desktop mcp-server --stdio` must parse");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_json_rpc_error_format() {
        let err = json_rpc_error(Some(serde_json::json!(1)), -32601, "Method not found");
        let parsed: serde_json::Value = serde_json::from_str(&err).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 1);
        assert_eq!(parsed["error"]["code"], -32601);
        assert_eq!(parsed["error"]["message"], "Method not found");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_json_rpc_error_null_id() {
        let err = json_rpc_error(None, -32700, "Parse error");
        let parsed: serde_json::Value = serde_json::from_str(&err).unwrap();
        assert!(parsed["id"].is_null());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_initialize() {
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        let request = JsonRpcRequest {
            id: Some(serde_json::json!(1)),
            method: "initialize".to_string(),
            params: Some(serde_json::json!({"protocolVersion": "2024-11-05"})),
        };
        let response = args.handle_request(&request).await;
        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["id"], 1);
        assert_eq!(parsed["result"]["protocolVersion"], "2024-11-05");
        assert!(parsed["result"]["capabilities"]["tools"].is_object());
        assert_eq!(
            parsed["result"]["serverInfo"]["name"],
            "ah-desktop-automation"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_tools_list() {
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        let request = JsonRpcRequest {
            id: Some(serde_json::json!(2)),
            method: "tools/list".to_string(),
            params: None,
        };
        let response = args.handle_request(&request).await;
        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["id"], 2);
        let tools = parsed["result"]["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        // Every tool should have name, description, and inputSchema.
        for tool in tools {
            assert!(tool["name"].is_string());
            assert!(tool["description"].is_string());
            assert!(tool["inputSchema"].is_object());
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_tools_call() {
        // The native describe-only answer (GuiAssert, the Linux default,
        // runs the tool instead).
        super::super::substrate::select_native_for_tests();
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        let request = JsonRpcRequest {
            id: Some(serde_json::json!(3)),
            method: "tools/call".to_string(),
            params: Some(serde_json::json!({
                "name": "desktop_get_tree",
                "arguments": { "app": "firefox" }
            })),
        };
        let response = args.handle_request(&request).await;
        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["id"], 3);
        let content = parsed["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        // The text should be valid JSON representing the DesktopRequest.
        let inner: serde_json::Value =
            serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert!(inner.is_object());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_notification_no_response() {
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        let request = JsonRpcRequest {
            id: None,
            method: "notifications/initialized".to_string(),
            params: None,
        };
        let response = args.handle_request(&request).await;
        assert!(response.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_unknown_method() {
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        let request = JsonRpcRequest {
            id: Some(serde_json::json!(99)),
            method: "unknown/method".to_string(),
            params: None,
        };
        let response = args.handle_request(&request).await;
        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["error"]["code"], -32601);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_unknown_notification_no_response() {
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        // Unknown method with no id = notification, should be silently ignored.
        let request = JsonRpcRequest {
            id: None,
            method: "notifications/something_else".to_string(),
            params: None,
        };
        let response = args.handle_request(&request).await;
        assert!(response.is_empty());
    }

    /// A remote-view `tools/call` that names no session is refused by the
    /// server, end to end, with the JSON-RPC error a client actually sees.
    ///
    /// The mapping-level refusal is asserted in `mcp_tools`; this is the same
    /// property one layer out, where it matters: the server's *own*
    /// `--session` is populated here, so a handler that quietly filled the gap
    /// with it would answer this call successfully. That is precisely the
    /// ambient "the" surface `specs/Interactive-Login-Requests.md` §"Guarantees
    /// That Fix Current Bugs" #3 retired, and it would be invisible at the
    /// mapping layer.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_remote_view_tools_call_without_a_session_is_refused() {
        let args = McpServerArgs {
            session: Some("d-the-servers-own".to_string()),
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        for tool in [
            "desktop_remote_view_start",
            "desktop_remote_view_stop",
            "desktop_remote_view_status",
        ] {
            let request = JsonRpcRequest {
                id: Some(serde_json::json!(7)),
                method: "tools/call".to_string(),
                // Every *other* required field is present, so `start` is
                // refused for the missing session and not for a missing relay.
                params: Some(serde_json::json!({
                    "name": tool,
                    "arguments": { "server_endpoint": "relay.example.com:21116" }
                })),
            };
            let response = args.handle_request(&request).await;
            let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
            assert_eq!(
                parsed["error"]["code"], -32602,
                "{tool} must refuse a call that names no session, got {parsed}"
            );
            let message = parsed["error"]["message"].as_str().unwrap_or_default();
            assert!(
                message.contains("session"),
                "{tool}'s refusal must name the key it wanted, got {message}"
            );
            assert!(
                parsed["result"].is_null(),
                "{tool} answered a session-less call: {parsed}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_tools_call_invalid_tool() {
        let args = McpServerArgs {
            session: None,
            endpoint: "http://127.0.0.1:4723".to_string(),
            stdio: true,
        };
        let request = JsonRpcRequest {
            id: Some(serde_json::json!(4)),
            method: "tools/call".to_string(),
            params: Some(serde_json::json!({
                "name": "nonexistent_tool",
                "arguments": {}
            })),
        };
        let response = args.handle_request(&request).await;
        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["error"]["code"], -32602);
    }
}
