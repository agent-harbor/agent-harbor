// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Connector Tool Gateway's interceptor: a stdio MCP proxy in front of a
//! Department SaaS connector's MCP server
//! (`specs/Department-SaaS-Connectors.md` §"Read-Only Default vs. Write-Gated
//! Tool Policies", milestone M3).
//!
//! `ah extensions connector-gateway --extension <NAME> -- <COMMAND> [ARGS...]`
//! runs the connector's real MCP server as a child and sits between it and the
//! agent. Every message the agent sends passes through [`Interceptor`]; the
//! server's output passes back untouched. For a `tools/call` the connector's
//! `[connector_policy]` (the pure decision of
//! `ah_extensions::capability::evaluate_connector_tool`) decides:
//!
//! - **read-only**: forwarded to the real server and run immediately;
//! - **write-gated**: **not forwarded**. The call is held as an approval
//!   proposal by the server (`POST /api/v1/proposals`) and the agent receives
//!   the structured `proposal_queued` result, so its session finishes cleanly
//!   instead of hanging;
//! - **forbidden**, or a tool no tier lists: refused here with a tool error;
//!   the real server never sees it.
//!
//! The launch path wraps a connector's stdio MCP server in this command
//! ([`ah_extensions::gateway_launch::wrap_connector_servers`]), so the agent has no route to the connector that
//! does not go through it.
//!
//! # Why the proxy forwards what it parsed, not what it read
//!
//! A message that is JSON the proxy and the real server could read differently
//! (a duplicate `"method"` key: one parser keeps the first, the other the last)
//! would let a `tools/call` pass as something else. The proxy therefore forwards
//! its own canonical re-serialization of the parsed message, never the original
//! bytes, so the server sees exactly the message the policy decided on. A line
//! that is not JSON is refused with a parse error rather than forwarded.
//!
//! # What this is not
//!
//! The proxy interposes on a **stdio** MCP server. An `http`/`sse` connector
//! server cannot be proxied this way, so the launch path refuses to start a
//! connector that declares one. It also does not rewrite `tools/list`: a
//! forbidden tool stays listed, and is refused when called.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use ah_extensions::ConnectorPolicy;
use ah_extensions::builtin::InstalledWithBuiltins;
use ah_extensions::capability::{ConnectorToolDecision, evaluate_connector_tool};
use ah_rest_api_contract::{CreateProposalRequest, CreateProposalResponse};
use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

use crate::config::ConfigResult;
use crate::rest_cli::RestTargetArgs;

/// The longest single JSON-RPC line the proxy accepts from the agent.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// The `_meta` key under which an agent may list the workspace-relative paths of
/// the documents a write-gated call cites (they are shown in the proposal).
pub const SUPPORTING_DOCUMENTS_META_KEY: &str = "ah.supportingDocuments";

/// JSON-RPC error codes the proxy answers with
/// (<https://www.jsonrpc.org/specification#error_object>).
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const INVALID_PARAMS: i64 = -32602;

/// Where the interceptor sends a write-gated call to be held.
pub trait ProposalSink {
    /// Hold the call; the answer is what the agent is told.
    fn hold(
        &self,
        request: CreateProposalRequest,
    ) -> impl std::future::Future<Output = std::result::Result<CreateProposalResponse, String>> + Send;
}

/// What the proxy does with one line from the agent.
#[derive(Debug, Clone, PartialEq)]
pub enum LineAction {
    /// Send this line to the real MCP server.
    Forward(String),
    /// Answer the agent with this line; the server sees nothing.
    Reply(String),
    /// Neither (a `tools/call` notification: no one can be answered).
    Drop,
}

/// The policy half of the proxy: decides what to do with each agent message.
pub struct Interceptor {
    extension: String,
    policy: ConnectorPolicy,
    workspace: PathBuf,
    session: Option<String>,
}

fn error_reply(id: &Value, code: i64, message: &str) -> LineAction {
    LineAction::Reply(
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            .to_string(),
    )
}

/// A tool result the agent reads as the tool's own, flagged as an error: MCP
/// reports a tool that could not run this way, so the model sees why.
fn tool_error(id: &Value, text: String) -> LineAction {
    LineAction::Reply(
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "content": [{ "type": "text", "text": text }], "isError": true },
        })
        .to_string(),
    )
}

fn is_tools_call(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("tools/call")
}

impl Interceptor {
    /// An interceptor for the connector Extension `extension` (whose validated
    /// policy is `policy`), holding proposals for `workspace`.
    pub fn new(
        extension: impl Into<String>,
        policy: ConnectorPolicy,
        workspace: impl Into<PathBuf>,
        session: Option<String>,
    ) -> Self {
        Self {
            extension: extension.into(),
            policy,
            workspace: workspace.into(),
            session,
        }
    }

    /// Decide what to do with one line the agent sent.
    pub async fn on_agent_line(&self, line: &str, sink: &impl ProposalSink) -> LineAction {
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(err) => {
                return error_reply(&Value::Null, PARSE_ERROR, &format!("not valid JSON: {err}"));
            }
        };
        match &message {
            Value::Array(batch) => {
                if batch.iter().any(is_tools_call) {
                    return error_reply(
                        &Value::Null,
                        INVALID_REQUEST,
                        "a batch containing tools/call is not accepted by the connector tool \
                         gateway: send each tool call as its own message",
                    );
                }
                LineAction::Forward(message.to_string())
            }
            Value::Object(_) if is_tools_call(&message) => self.on_tool_call(&message, sink).await,
            _ => LineAction::Forward(message.to_string()),
        }
    }

    async fn on_tool_call(&self, message: &Value, sink: &impl ProposalSink) -> LineAction {
        // A request without an id is a notification: nothing could be answered,
        // and the call must not run either way.
        let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
            return LineAction::Drop;
        };
        let params = message.get("params");
        let Some(tool) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
            return error_reply(id, INVALID_PARAMS, "tools/call needs params.name");
        };
        match evaluate_connector_tool(&self.policy, tool) {
            ConnectorToolDecision::ReadOnly => LineAction::Forward(message.to_string()),
            ConnectorToolDecision::Forbidden(reason) => tool_error(
                id,
                format!("{} The tool was not executed.", reason.describe(tool)),
            ),
            ConnectorToolDecision::WriteGated(_) => {
                let arguments =
                    params.and_then(|p| p.get("arguments")).cloned().unwrap_or(Value::Null);
                let supporting_documents = params
                    .and_then(|p| p.get("_meta"))
                    .and_then(|meta| meta.get(SUPPORTING_DOCUMENTS_META_KEY))
                    .and_then(Value::as_array)
                    .map(|docs| docs.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let request = CreateProposalRequest {
                    extension: self.extension.clone(),
                    tool: tool.to_string(),
                    arguments,
                    workspace_path: self.workspace.to_string_lossy().into_owned(),
                    session_id: self.session.clone(),
                    supporting_documents,
                };
                match sink.hold(request).await {
                    Ok(held) => {
                        let answer = json!({
                            "status": held.status,
                            "proposal_id": held.proposal_id,
                            "artifact_path": held.artifact_path,
                            "approval_category": held.approval_category,
                        });
                        LineAction::Reply(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{
                                        "type": "text",
                                        "text": format!(
                                            "{tool} is a write-gated tool and was not executed. \
                                             It was held for approval: {answer}"
                                        ),
                                    }],
                                    "structuredContent": answer,
                                    "isError": false,
                                },
                            })
                            .to_string(),
                        )
                    }
                    // Nothing was recorded, so nothing is pending and nothing ran.
                    Err(why) => tool_error(
                        id,
                        format!(
                            "{tool} is a write-gated tool and could not be held for approval \
                             ({why}). It was not executed."
                        ),
                    ),
                }
            }
        }
    }
}

/// The server-backed sink: `POST /api/v1/proposals`.
pub struct RestProposalSink {
    target: crate::rest_cli::RestTarget,
}

impl ProposalSink for RestProposalSink {
    async fn hold(
        &self,
        request: CreateProposalRequest,
    ) -> std::result::Result<CreateProposalResponse, String> {
        self.target
            .rest_client()
            .create_proposal(&request)
            .await
            .map_err(|err| crate::rest_cli::describe_rest_client_error(&err))
    }
}

/// `ah extensions connector-gateway`: run a connector's MCP server behind the
/// Connector Tool Gateway.
#[derive(Debug, Clone, Args)]
pub struct GatewayArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The connector Extension whose `[connector_policy]` governs the tools
    #[arg(long, value_name = "NAME")]
    pub extension: String,
    /// The workspace proposals are written under (default: the current directory)
    #[arg(long, value_name = "DIR")]
    pub workspace: Option<PathBuf>,
    /// The requesting session id recorded on each proposal
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    /// The connector's real MCP server command and arguments
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// The `[connector_policy]` of the installed or built-in connector `name`.
/// Refuses (rather than passing everything through) when there is none: a
/// gateway with no policy would be no gateway.
pub fn load_connector_policy(name: &str) -> Result<ConnectorPolicy> {
    let store =
        InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots());
    let manifest = store
        .layered()
        .manifest(name)?
        .with_context(|| format!("Extension '{name}' is not installed"))?;
    if !manifest.has_category(ah_extensions::SAAS_CONNECTOR_CATEGORY) {
        bail!("Extension '{name}' is not a saas-connector, so it has no tool policy to enforce");
    }
    manifest
        .connector_policy
        .with_context(|| format!("Extension '{name}' declares no [connector_policy]"))
}

type SharedOut = Arc<Mutex<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>>;

async fn write_line(out: &SharedOut, line: &str) -> std::io::Result<()> {
    let mut out = out.lock().await;
    out.write_all(line.as_bytes()).await?;
    out.write_all(b"\n").await?;
    out.flush().await
}

impl GatewayArgs {
    /// Run the proxy until the agent closes its side or the server exits;
    /// returns the real server's exit status.
    pub async fn run(self, config: &ConfigResult) -> Result<std::process::ExitStatus> {
        let policy = load_connector_policy(&self.extension)?;
        let workspace = match &self.workspace {
            Some(dir) => dir.clone(),
            None => std::env::current_dir().context("the current directory")?,
        };
        let workspace = workspace
            .canonicalize()
            .with_context(|| format!("workspace {}", workspace.display()))?;
        let target = self.rest.client_or_start_local_daemon(&config.config).await?;
        let interceptor = Interceptor::new(
            self.extension.clone(),
            policy,
            workspace,
            self.session.clone(),
        );
        let sink = RestProposalSink { target };
        let (program, arguments) = self.command.split_first().context("no server command given")?;
        run_proxy(
            &interceptor,
            &sink,
            program,
            arguments,
            tokio::io::stdin(),
            tokio::io::stdout(),
        )
        .await
    }
}

/// Spawn `program` and proxy between `agent_in`/`agent_out` and it.
///
/// Split out of [`GatewayArgs::run`] so tests can drive it over pipes.
pub async fn run_proxy(
    interceptor: &Interceptor,
    sink: &impl ProposalSink,
    program: &str,
    arguments: &[String],
    agent_in: impl tokio::io::AsyncRead + Unpin,
    agent_out: impl tokio::io::AsyncWrite + Send + Unpin + 'static,
) -> Result<std::process::ExitStatus> {
    let mut child = tokio::process::Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting the connector's MCP server `{program}`"))?;
    let mut server_in = child.stdin.take().context("server stdin")?;
    let server_out = child.stdout.take().context("server stdout")?;
    let out: SharedOut = Arc::new(Mutex::new(Box::new(agent_out)));

    // The server's output reaches the agent unchanged, one whole line at a time
    // under the same lock the proxy's own replies take.
    let relay_out = Arc::clone(&out);
    let relay = tokio::spawn(async move {
        let mut lines = BufReader::new(server_out);
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if write_line(&relay_out, line.trim_end_matches(['\r', '\n'])).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut agent = BufReader::new(agent_in);
    let mut line = String::new();
    loop {
        line.clear();
        let read = agent.read_line(&mut line).await.context("reading the agent's message")?;
        if read == 0 {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            write_line(
                &out,
                &error_json(
                    INVALID_REQUEST,
                    "the message is larger than the gateway accepts",
                ),
            )
            .await?;
            continue;
        }
        let text = line.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            continue;
        }
        match interceptor.on_agent_line(text, sink).await {
            LineAction::Forward(message) => {
                server_in.write_all(message.as_bytes()).await?;
                server_in.write_all(b"\n").await?;
                server_in.flush().await?;
            }
            LineAction::Reply(reply) => write_line(&out, &reply).await?,
            LineAction::Drop => {}
        }
    }
    // The agent closed its side: let the server finish and flush its output.
    drop(server_in);
    let status = child.wait().await.context("waiting for the connector's MCP server")?;
    let _ = relay.await;
    Ok(status)
}

fn error_json(code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": null, "error": { "code": code, "message": message } })
        .to_string()
}

#[cfg(test)]
mod tests {
    //! The interceptor's policy decisions, and the proxy over real pipes and a
    //! real child process.
    //!
    //! The proposal sink is a recorder: the claim here is what the interceptor
    //! sends and answers; holding a proposal for real (artifact, ledger,
    //! escalation) is `ah-extensions`' and the server's, tested there and in
    //! `tests/connector_gateway_cli.rs` end to end.

    use std::sync::Mutex;

    use ah_extensions::test_support::{
        MERCURY_TREASURY_TOML, STRIPE_FINANCE_TOML, connector_policy,
    };

    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        held: Mutex<Vec<CreateProposalRequest>>,
        fail: bool,
    }

    impl ProposalSink for RecordingSink {
        async fn hold(
            &self,
            request: CreateProposalRequest,
        ) -> std::result::Result<CreateProposalResponse, String> {
            if self.fail {
                return Err("the server is unreachable".to_string());
            }
            let id = "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B".to_string();
            self.held.lock().unwrap().push(request);
            Ok(CreateProposalResponse {
                    status: "proposal_queued".to_string(),
                    proposal_id: id,
                    artifact_path: "departments/finance/outbox/refunds/prop_x.md".to_string(),
                    approval_category: "spend.approve".to_string(),
                    proposal: serde_json::from_value(json!({
                        "id": "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B", "extension": "stripe-finance",
                        "department": "finance", "tool": "stripe.refunds.create",
                        "approval_category": "spend.approve", "arguments": {},
                        "artifact_path": "x", "summary": "s", "created_at": "t",
                        "routing": { "category": "spend.approve", "chain": [], "levels": [], "outcome": "unrestricted" },
                        "status": "pending", "execution": { "state": "not_started" }
                    }))
                    .unwrap(),
                })
        }
    }

    fn stripe() -> Interceptor {
        Interceptor::new(
            "stripe-finance",
            connector_policy(STRIPE_FINANCE_TOML),
            "/ws",
            Some("session-1".to_string()),
        )
    }

    fn call(id: Value, tool: &str, arguments: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": tool, "arguments": arguments } })
            .to_string()
    }

    fn reply(action: &LineAction) -> Value {
        match action {
            LineAction::Reply(text) => serde_json::from_str(text).expect("a JSON reply"),
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_read_only_call_is_forwarded_and_never_held() {
        let sink = RecordingSink::default();
        let action = stripe()
            .on_agent_line(&call(json!(7), "stripe.balance.get", json!({})), &sink)
            .await;
        let LineAction::Forward(forwarded) = action else {
            panic!("forwarded")
        };
        let parsed: Value = serde_json::from_str(&forwarded).unwrap();
        assert_eq!(parsed["params"]["name"], "stripe.balance.get");
        assert_eq!(parsed["id"], 7);
        assert!(sink.held.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_write_gated_call_is_held_not_forwarded_and_the_agent_is_told() {
        let sink = RecordingSink::default();
        let line = json!({
            "jsonrpc": "2.0", "id": "r-1", "method": "tools/call",
            "params": {
                "name": "stripe.refunds.create",
                "arguments": { "amount_usd": 150, "charge": "ch_1" },
                "_meta": { SUPPORTING_DOCUMENTS_META_KEY: ["departments/finance/inbox/stripe/ch_1.json", 7] },
            },
        })
        .to_string();
        let action = stripe().on_agent_line(&line, &sink).await;
        let answer = reply(&action);
        assert_eq!(answer["id"], "r-1");
        assert_eq!(answer["result"]["isError"], false);
        assert_eq!(
            answer["result"]["structuredContent"]["status"],
            "proposal_queued"
        );
        assert_eq!(
            answer["result"]["structuredContent"]["proposal_id"],
            "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B"
        );
        assert!(
            answer["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("was not executed")
        );
        // What the server was asked to hold: the exact arguments, the
        // connector, the workspace, the session and only string citations.
        let held = sink.held.lock().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].extension, "stripe-finance");
        assert_eq!(held[0].tool, "stripe.refunds.create");
        assert_eq!(
            held[0].arguments,
            json!({ "amount_usd": 150, "charge": "ch_1" })
        );
        assert_eq!(held[0].workspace_path, "/ws");
        assert_eq!(held[0].session_id.as_deref(), Some("session-1"));
        assert_eq!(
            held[0].supporting_documents,
            ["departments/finance/inbox/stripe/ch_1.json"]
        );
    }

    #[tokio::test]
    async fn forbidden_and_unclassified_calls_are_refused_with_a_tool_error() {
        let sink = RecordingSink::default();
        for tool in [
            "stripe.payouts.create",
            "stripe.accounts.delete",
            "stripe.unknown",
            "Stripe.balance.get",
        ] {
            let action = stripe().on_agent_line(&call(json!(1), tool, json!({})), &sink).await;
            let answer = reply(&action);
            assert_eq!(answer["result"]["isError"], true, "{tool}");
            assert!(
                answer["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("not executed"),
                "{tool}"
            );
        }
        // A treasury connector's catch-all.
        let mercury = Interceptor::new(
            "mercury-brex-treasury",
            connector_policy(MERCURY_TREASURY_TOML),
            "/ws",
            None,
        );
        let answer = reply(
            &mercury
                .on_agent_line(&call(json!(2), "mercury.wires.create", json!({})), &sink)
                .await,
        );
        assert_eq!(answer["result"]["isError"], true);
        assert!(matches!(
            mercury
                .on_agent_line(&call(json!(3), "mercury.accounts.list", json!({})), &sink)
                .await,
            LineAction::Forward(_)
        ));
        assert!(sink.held.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_hold_that_fails_fails_the_call_without_running_it() {
        let sink = RecordingSink {
            fail: true,
            ..Default::default()
        };
        let action = stripe()
            .on_agent_line(
                &call(
                    json!(5),
                    "stripe.refunds.create",
                    json!({ "amount_usd": 1 }),
                ),
                &sink,
            )
            .await;
        let answer = reply(&action);
        assert_eq!(answer["result"]["isError"], true);
        assert!(
            answer["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("could not be held")
        );
    }

    #[tokio::test]
    async fn malformed_and_ambiguous_messages_fail_closed() {
        let sink = RecordingSink::default();
        let interceptor = stripe();
        // Not JSON: refused with a parse error, not forwarded.
        let answer =
            reply(&interceptor.on_agent_line("{\"method\": \"tools/call\", oops", &sink).await);
        assert_eq!(answer["error"]["code"], -32700);
        // A tools/call with no id is a notification: dropped, never run.
        let notification = json!({ "jsonrpc": "2.0", "method": "tools/call", "params": { "name": "stripe.balance.get" } }).to_string();
        assert_eq!(
            interceptor.on_agent_line(&notification, &sink).await,
            LineAction::Drop
        );
        // No tool name.
        let nameless =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {} }).to_string();
        assert_eq!(
            reply(&interceptor.on_agent_line(&nameless, &sink).await)["error"]["code"],
            -32602
        );
        // A batch carrying a tool call is refused; a batch without one passes.
        let batch = format!(
            "[{}, {}]",
            call(json!(1), "stripe.refunds.create", json!({})),
            r#"{"jsonrpc":"2.0","method":"ping","id":2}"#
        );
        assert_eq!(
            reply(&interceptor.on_agent_line(&batch, &sink).await)["error"]["code"],
            -32600
        );
        let harmless = r#"[{"jsonrpc":"2.0","method":"ping","id":2}]"#;
        assert!(matches!(
            interceptor.on_agent_line(harmless, &sink).await,
            LineAction::Forward(_)
        ));
        // Duplicate keys cannot make a tools/call pass as another method: what
        // is forwarded is the parsed message, in which the LAST "method" wins,
        // and that one is judged.
        let sneaky = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","method":"tools/call","params":{"name":"stripe.refunds.create","arguments":{"amount_usd":1}}}"#;
        assert_eq!(
            reply(&interceptor.on_agent_line(sneaky, &sink).await)["result"]["structuredContent"]["status"],
            "proposal_queued"
        );
        let sneaky_forbidden = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"stripe.balance.get","name":"stripe.payouts.create"}}"#;
        assert_eq!(
            reply(&interceptor.on_agent_line(sneaky_forbidden, &sink).await)["result"]["isError"],
            true
        );
        // Other methods pass through unchanged in meaning.
        let list = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#;
        let LineAction::Forward(out) = interceptor.on_agent_line(list, &sink).await else {
            panic!()
        };
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            serde_json::from_str::<Value>(list).unwrap()
        );
    }
}
