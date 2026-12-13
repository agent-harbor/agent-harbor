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
//! server's output passes back untouched except for its answers to the agent's
//! `tools/list` requests (below). For a `tools/call` the connector's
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
//! ([`ah_extensions::gateway_launch::wrap_connector_servers`]), so the agent's MCP
//! route to the connector always goes through it. (Until the credential broker
//! placeholders exist a cleartext credential in the sandbox would be a route
//! around it, so a connector with write-gated tools that declares one is
//! refused at launch; see `specs/Department-SaaS-Connectors.md` §"The
//! interceptor".) A held call is bound to the gateway's `--session`: the server
//! takes the proposal's workspace from its record of that session. The
//! gateway refuses to start without a non-blank `--session`, naming the
//! connector, before it starts the connector's server: every connector call
//! belongs to a session (`specs/Department-SaaS-Connectors.md` § "Every
//! connector call has a session").
//!
//! # The capability policy decides the reads
//!
//! A read-tier tool runs inside the session only when the session's effective
//! capability policy makes its operation `(capability, read_only)`
//! `unattended` (`specs/Department-SaaS-Connectors.md` § "What each effect
//! does to a connector call"; `specs/Interactive-Login-Requests.md`
//! APR-AREQ11). The capability is the tool's **tool capability**: the
//! capability its entry names, with the connector's and the tool's segments
//! (`ledger.read.xero_accounting.xero_invoices_list`, § "Capability sets",
//! `ah_extensions::capability::operation_capability`), so an entry keyed by
//! its family, its connector or the tool itself decides it, with `exclude`
//! and `admitted`, as the server resolved it. The gateway keeps a copy of that policy
//! ([`super::gateway_policy::PolicyCache`]), read from
//! `GET /api/v1/sessions/{id}/capability-policy` through the client it holds
//! proposals with, and decides from it:
//!
//! - `unattended`: forwarded, as before the policy layer, and recorded in the
//!   call log once the connector answers ([`super::gateway_policy::CallLog`]);
//! - `denied`: hidden from `tools/list`, and a call gets a tool error naming
//!   the capability and the key that decided;
//! - `approval`: not forwarded. Holding a read for approval
//!   (`POST /api/v1/proposals` accepting a read-tier tool, and the executor
//!   running it with the session credential) is not built yet, so the call
//!   gets a tool error saying so, naming the capability and the key. Under the
//!   default preset `standard` this does not happen: `tier:read_only` is
//!   `unattended` there.
//!
//! The gateway **fails closed**: when a read of the policy fails, no
//! read-tier call is forwarded.
//!
//! # Under a third-party grant: held or refused, never unattended
//!
//! In a `third_party_no_store` session every department connector tool is
//! cross-service, and a call to it is held for a first-party user's approval
//! or refused (M8 slice C; the platform's Third-Party-Web-Integration.md
//! § "Department SaaS connector hosts through the out-of-uid broker", rule
//! 10; `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
//! connector hosts (M8)", item 7). The effect the copy resolved passes through
//! [`connector_call_effect`], which turns `unattended` into `approval`:
//!
//! - a read-tier call is never forwarded. `denied` keeps its refusal; any
//!   other effect refuses it naming the rule, because a held read cannot be
//!   executed yet (a gateway with no copy refuses every read anyway);
//! - a write-gated call is held through `POST /api/v1/proposals`, as in every
//!   session, and a `denied` one is refused as below. The server holds every
//!   write-gated call it accepts: settling an `unattended` one by policy is
//!   not built, and when it is, the server must decide the grant from its own
//!   record of the session (DSC M8 item 3, decision D6), not from this
//!   gateway.
//!
//! The class comes from `--session-trust-class` over the grant marker in the
//! gateway's environment (below). Both reach the gateway through the agent,
//! which starts it as one of its MCP servers, so this hold is the route the
//! agent's MCP client takes, not a boundary against a compromised agent
//! process: such a process can start the connector's server without the
//! gateway. Against it the binding enforcement is the credential's absence
//! (a third-party session launches no credentialed connector, decision F3)
//! and the server's own hold of write-gated calls.
//!
//! Write-gated calls are sent to the server to be held, as before; the server
//! decides them with its own resolution (it selects the capability, and
//! refuses a `denied` one with `403` `capability-denied`). The copy decides
//! only one thing about them: a write-gated tool whose rule's own capability
//! the copy makes `denied` in the `write_gated` tier is hidden from
//! `tools/list`, and a call of it gets a tool error naming the capability and
//! the key, with nothing sent to the server. Without a copy a write-gated call
//! is not refused on that account. Every answer of `POST /api/v1/proposals`,
//! the held call and the refusal alike, carries the policy revision, and a
//! newer one makes the copy be read again (APR-AREQ11).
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
//! connector that declares one.
//!
//! # `tools/list` advertises only the tools the agent may call
//!
//! The connector's answer to each `tools/list` request the agent sent is
//! rewritten so that it lists only the tools the policy classifies read-only or
//! write-gated ([`ToolsListFilter`]): a forbidden tool, a tool no tier lists, and
//! under `forbidden_tools = ["*"]` everything outside `read_only_tools` are
//! removed, on every page of a paginated list (`nextCursor` is kept). The filter
//! is not the enforcement: a call to a hidden tool is refused exactly as before.
//! It keeps the model from planning around tools it can never run.
//!
//! The interceptor records the id of each pending `tools/list`; the relay parses
//! a server line only while one is pending, rewrites only the line that answers
//! it, and relays every other line as the server wrote it. An answer it cannot
//! filter (not JSON, over the line limit, no `result.tools` array) is replaced by
//! a JSON-RPC error: an unfiltered list never reaches the agent.
//!
//! # Which server program runs
//!
//! A built-in connector's manifest declares the bare `ah-mcp-connector`. The
//! gateway starts the one installed beside its own `ah` executable and never
//! one found on `PATH`, because the server receives the connector's
//! credential environment; when it is missing the gateway refuses to start
//! (operator decision S, `specs/Department-SaaS-Connectors.md` § The connector
//! server). An installed (third-party) Extension's command is spawned as
//! declared, so a bare name is looked up on `PATH`
//! ([`ah_extensions::gateway_launch::resolve_connector_server`]).
//!
//! # A tokenized argument in a `third_party_no_store` session
//!
//! The session's LLM proxy replaces connector data (IBANs, tax ids, contact
//! PII) with `[AH_TKN_<12 hex>]` tokens before the provider sees it
//! (Department SaaS Connectors M7f, decision E). In a trusted-local session it
//! restores them in the provider's answer, so the agent's tool calls carry the
//! real values. In a `third_party_no_store` session nothing restores a token,
//! so a tool call whose arguments carry one would run the connector on a
//! placeholder; the gateway refuses it with a tool error, and neither the
//! connector nor the proposal store sees it. The session's class comes from
//! `--session-trust-class` over the grant marker in the gateway's own
//! environment, which is a floor the flag can only make stricter.

use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, PoisonError};

use ah_config_types::session_trust::{
    SessionTrustClass, ThirdPartyGrantPresence, resolve_session_trust_class,
    third_party_grant_presence_from_env,
};
use ah_extensions::ConnectorPolicy;
use ah_extensions::approved_call::APPROVED_CALL_ENV;
use ah_extensions::builtin::{ExtensionSource, InstalledWithBuiltins};
use ah_extensions::capability::{
    ConnectorToolDecision, evaluate_connector_tool, operation_capability,
};
use ah_extensions::connector_capability::connector_call_effect;
use ah_extensions::gateway_launch::{ConnectorOrigin, resolve_connector_server};
use ah_rest_api_contract::{
    CreateProposalRequest, CreateProposalResponse, Effect, SessionEffectivePolicy,
};
use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

use super::gateway_policy::{
    CallLog, CallOutcome, CallRecord, GatewayClock, PolicyCache, PolicySource, READ_ONLY_TIER,
    SystemClock, WRITE_GATED_TIER,
};
use super::wrapped_mcp::{DRIFT_LOG_FILE, Lookup, WrappedTools, append_drift_record, drift_report};
use crate::config::ConfigResult;
use crate::rest_cli::RestTargetArgs;

/// The longest single JSON-RPC line the proxy accepts from the agent, and
/// relays from the connector's MCP server.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// The most `tools/list` requests the gateway tracks at once. A further one is
/// answered with an error and not forwarded, so a server that never answers
/// cannot make the set grow without bound.
pub const MAX_PENDING_TOOLS_LISTS: usize = 32;

/// The `_meta` key under which an agent may list the workspace-relative paths of
/// the documents a write-gated call cites (they are shown in the proposal).
pub const SUPPORTING_DOCUMENTS_META_KEY: &str = "ah.supportingDocuments";

/// JSON-RPC error codes the proxy answers with
/// (<https://www.jsonrpc.org/specification#error_object>).
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

/// Why the server did not hold a write-gated call: what the agent is told,
/// and the policy revision the refusal carried, if any (a `403`
/// `capability-denied` carries it, `specs/Interactive-Login-Requests.md`
/// APR-AREQ11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldRefusal {
    /// The refusal in the server's words.
    pub message: String,
    /// The current policy revision, when the refusal named one.
    pub policy_revision: Option<u64>,
}

impl From<String> for HoldRefusal {
    fn from(message: String) -> Self {
        Self {
            message,
            policy_revision: None,
        }
    }
}

/// Where the interceptor sends a write-gated call to be held.
pub trait ProposalSink {
    /// Hold the call; the answer is what the agent is told.
    fn hold(
        &self,
        request: CreateProposalRequest,
    ) -> impl std::future::Future<Output = std::result::Result<CreateProposalResponse, HoldRefusal>> + Send;

    /// Tell the session's owner that the tools of a wrapped upstream MCP server
    /// drifted from the Extension's classification (`report` says which tools
    /// are held back). Called once per distinct drift. The default records it at
    /// the `ah_audit` target, the gateway's audit record; a sink with a channel to
    /// the owner overrides it.
    fn report_drift(
        &self,
        extension: &str,
        session: &str,
        report: &str,
    ) -> impl std::future::Future<Output = ()> + Send {
        tracing::warn!(
            target: "ah_audit",
            event = "wrapped_mcp_tool_drift",
            extension = %extension,
            session = %session,
            report = %report,
            "a wrapped upstream MCP server's tools drifted from the Extension's classification"
        );
        std::future::ready(())
    }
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
    /// The session every call belongs to: its policy decides the reads, and
    /// every held proposal is bound to it. Never blank
    /// ([`require_gateway_session`]).
    session: String,
    /// The session's trust class. Under `third-party-no-store` a call whose
    /// arguments carry an `[AH_TKN_…]` token is refused (M7f), and no
    /// connector call runs unattended: a read-tier call is refused (M8
    /// slice C, [`third_party_read_refusal`]).
    trust_class: SessionTrustClass,
    /// Shared with the relay of the server's output, which filters the answers
    /// to the `tools/list` requests recorded here.
    tools_list: Arc<ToolsListFilter>,
    /// The copy of the session's effective capability policy that decides the
    /// read-tier calls (shared with the `tools/list` filter, which hides the
    /// denied ones).
    policy_cache: Arc<PolicyCache>,
    /// Where each forwarded read-tier call is recorded once it ends (shared
    /// with the relay, which sees the connector's answers).
    call_log: Arc<CallLog>,
    /// For a wrapped upstream MCP server: what the latest `tools/list` showed
    /// of its tools. Shared with the `tools/list` filter, which feeds it. `None`
    /// for every other connector.
    wrapped: Option<Arc<WrappedTools>>,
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

fn is_tools_list(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("tools/list")
}

impl Interceptor {
    /// An interceptor for the connector Extension `extension` (whose validated
    /// policy is `policy`), deciding calls for the session `session`: the
    /// server holds its write-gated calls as proposals for that session and
    /// takes their workspace from it (operator decision B).
    ///
    /// The read-tier calls are decided by the session's effective capability
    /// policy, read through the sink's [`PolicySource`] when a decision first
    /// needs it. There is no interceptor without a session
    /// (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session"): a blank `session` is refused, naming the connector
    /// ([`require_gateway_session`]). The call log goes to the `ah_audit`
    /// target only until [`Self::with_call_log`] names its file.
    pub fn new(
        extension: impl Into<String>,
        policy: ConnectorPolicy,
        session: &str,
    ) -> Result<Self> {
        let extension: String = extension.into();
        let session = require_gateway_session(&extension, Some(session))?;
        let clock: Arc<dyn GatewayClock> = Arc::new(SystemClock);
        let policy_cache = Arc::new(PolicyCache::new(session.clone(), Arc::clone(&clock)));
        Ok(Self {
            extension: extension.clone(),
            tools_list: Arc::new(ToolsListFilter::with_policy_cache(
                extension.clone(),
                policy.clone(),
                Arc::clone(&policy_cache),
            )),
            policy,
            session,
            trust_class: SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent),
            policy_cache,
            call_log: Arc::new(CallLog::new(None, clock)),
            wrapped: None,
        })
    }

    /// The `tools/list` filter rebuilt for the current policy, copy and wrapped
    /// server, so a builder that changes one of them keeps the others.
    fn rebuild_filter(&mut self) {
        let mut filter = ToolsListFilter::with_policy_cache(
            self.extension.clone(),
            self.policy.clone(),
            Arc::clone(&self.policy_cache),
        );
        if let Some(wrapped) = &self.wrapped {
            filter = filter.with_wrapped_state(Arc::clone(wrapped));
        }
        self.tools_list = Arc::new(filter);
    }

    /// This interceptor for a wrapped upstream MCP server (surface 3): the
    /// agent sees the vendor's tool names, and `wrapped` maps each to its
    /// operation, hides and refuses the tools it holds back, and refuses every
    /// call before the first `tools/list`.
    pub fn with_wrapped(mut self, wrapped: WrappedTools) -> Self {
        self.wrapped = Some(Arc::new(wrapped));
        self.rebuild_filter();
        self
    }

    /// This interceptor measuring the copy's age, and timing its call-log
    /// records, with `clock` (tests drive the 30-second rule with it).
    pub fn with_clock(mut self, clock: Arc<dyn GatewayClock>) -> Self {
        self.policy_cache = Arc::new(PolicyCache::new(self.session.clone(), Arc::clone(&clock)));
        self.rebuild_filter();
        let path = self.call_log.path().map(std::path::Path::to_path_buf);
        self.call_log = Arc::new(CallLog::new(path, clock));
        self
    }

    /// This interceptor appending its call log to `path` (JSON Lines), as
    /// well as emitting it at the `ah_audit` target.
    pub fn with_call_log(mut self, path: std::path::PathBuf) -> Self {
        self.call_log = Arc::new(CallLog::new(
            Some(path),
            Arc::clone(self.policy_cache.clock()),
        ));
        self
    }

    /// The copy of the session's effective capability policy.
    pub fn policy_cache(&self) -> Arc<PolicyCache> {
        Arc::clone(&self.policy_cache)
    }

    /// The call log the relay records answers in.
    pub fn call_log(&self) -> Arc<CallLog> {
        Arc::clone(&self.call_log)
    }

    /// This interceptor for a session of `trust_class` (the default is
    /// trusted-local, which [`GatewayArgs::run`] never relies on: it always
    /// resolves the class from the flag and the grant marker).
    pub fn with_trust_class(mut self, trust_class: SessionTrustClass) -> Self {
        self.trust_class = trust_class;
        self
    }

    /// The `tools/list` filter the relay of the server's output applies.
    pub fn tools_list_filter(&self) -> Arc<ToolsListFilter> {
        Arc::clone(&self.tools_list)
    }

    /// Decide what to do with one line the agent sent.
    pub async fn on_agent_line(
        &self,
        line: &str,
        sink: &(impl ProposalSink + PolicySource),
    ) -> LineAction {
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(err) => {
                return error_reply(&Value::Null, PARSE_ERROR, &format!("not valid JSON: {err}"));
            }
        };
        // A drift the relay found in the last `tools/list` answer is reported
        // here, where the gateway has its channel to the daemon.
        if let Some(report) = self.tools_list.take_drift_report() {
            sink.report_drift(&self.extension, &self.session, &report).await;
            if let Some(log) = self.call_log.path() {
                let path = log.with_file_name(DRIFT_LOG_FILE);
                if let Err(error) =
                    append_drift_record(&path, &self.extension, &self.session, &report)
                {
                    tracing::warn!(path = %path.display(), error = %error, "the drift record could not be appended to");
                }
            }
        }
        match &message {
            Value::Array(batch) => {
                // A batched `tools/list` would be answered by a batch, which the
                // relay does not filter; refusing it keeps every list answer one
                // the relay can match and rewrite.
                if batch.iter().any(|item| is_tools_call(item) || is_tools_list(item)) {
                    return error_reply(
                        &Value::Null,
                        INVALID_REQUEST,
                        "a batch containing tools/call or tools/list is not accepted by the \
                         connector tool gateway: send each as its own message",
                    );
                }
                LineAction::Forward(message.to_string())
            }
            Value::Object(_) if is_tools_call(&message) => self.on_tool_call(&message, sink).await,
            Value::Object(_) if is_tools_list(&message) => self.on_tools_list(&message, sink).await,
            _ => LineAction::Forward(message.to_string()),
        }
    }

    /// Record a `tools/list` request so its answer is filtered, then forward it.
    /// The policy copy is brought up to date first, so the answer hides the
    /// tools the session's policy denies now.
    async fn on_tools_list(&self, message: &Value, source: &impl PolicySource) -> LineAction {
        // Without an id nothing answers it; a server that answered anyway would
        // answer with an id no filter could match, so it is not sent at all.
        let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
            return LineAction::Drop;
        };
        // A copy that cannot be read hides nothing: the read-tier tools stay
        // listed (none is known to be denied), and each call of one is refused
        // until a read succeeds.
        let _ = self.policy_cache.fresh(source).await;
        match self.tools_list.register(id) {
            Ok(()) => LineAction::Forward(message.to_string()),
            Err(why) => error_reply(id, INVALID_REQUEST, &why),
        }
    }

    async fn on_tool_call(
        &self,
        message: &Value,
        sink: &(impl ProposalSink + PolicySource),
    ) -> LineAction {
        // A request without an id is a notification: nothing could be answered,
        // and the call must not run either way.
        let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
            return LineAction::Drop;
        };
        let params = message.get("params");
        let Some(tool) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
            return error_reply(id, INVALID_PARAMS, "tools/call needs params.name");
        };
        // A wrapped upstream server's tools carry the vendor's names; the call is
        // judged as the operation the map gives that name, and a tool the map
        // holds back (unmapped or drifted) or any call before the first
        // `tools/list` is refused.
        let operation;
        let tool = match &self.wrapped {
            None => tool,
            Some(wrapped) => match wrapped.lookup(tool) {
                Lookup::Operation(mapped) => {
                    operation = mapped;
                    operation.as_str()
                }
                Lookup::Held => {
                    return tool_error(
                        id,
                        format!(
                            "{tool} is not available: it is not classified by the Extension, or \
                             it changed since the Extension classified it. It was not executed."
                        ),
                    );
                }
                Lookup::NotListed => {
                    return tool_error(
                        id,
                        format!(
                            "{tool} was not executed: this connector's tools have not been \
                             listed yet. Send tools/list first."
                        ),
                    );
                }
            },
        };
        let decision = evaluate_connector_tool(&self.policy, tool);
        // M7f: in a `third_party_no_store` session nothing restores a token, so
        // a call that would run (read-only) or be held (write-gated) on one is
        // refused before either; a forbidden call is refused below anyway.
        if !matches!(decision, ConnectorToolDecision::Forbidden(_))
            && self.trust_class.third_party_no_store().is_some()
            && params.and_then(|p| p.get("arguments")).is_some_and(|arguments| {
                ah_active_proxy::shield::contains_token(&arguments.to_string())
            })
        {
            return tool_error(
                id,
                format!(
                    "{tool} was not executed: its arguments carry a shielded placeholder \
                     ([AH_TKN_…]). This session is third-party-no-store, so the placeholder \
                     cannot be restored to the value it stands for, and the connector would act \
                     on the placeholder instead. Call the tool with values that are not shielded."
                ),
            );
        }
        match decision {
            ConnectorToolDecision::ReadOnly(entry) => {
                // A read's capability is its tool capability
                // (`specs/Department-SaaS-Connectors.md` § "Capability sets",
                // "Each operation's capability"), which the copy is keyed by.
                let capability = operation_capability(&self.extension, &entry.capability, tool);
                self.on_read(id, tool, &capability, message, sink).await
            }
            ConnectorToolDecision::Forbidden(reason) => tool_error(
                id,
                format!("{} The tool was not executed.", reason.describe(tool)),
            ),
            ConnectorToolDecision::WriteGated(rule) => {
                let session_id = self.session.clone();
                // The gateway judges only the tool capability, for the call's
                // tool, of the rule's own capability (§ "What each effect does
                // to a connector call"); the server judges the `escalate` ones.
                let capability = operation_capability(&self.extension, &rule.capability, tool);
                if let Some(refusal) = self.denied_write(id, tool, &capability, sink).await {
                    return refusal;
                }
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
                    session_id,
                    supporting_documents,
                };
                match sink.hold(request).await {
                    Ok(held) => {
                        // APR-AREQ11: the answer carries the policy revision; a
                        // newer one makes the copy be read again.
                        if let Some(revision) = held.policy_revision {
                            self.policy_cache.note_revision(revision);
                        }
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
                    // A refusal carries the policy revision too (APR-AREQ11:
                    // a `403` `capability-denied` names it); a newer one makes
                    // the copy be read again.
                    Err(refusal) => {
                        if let Some(revision) = refusal.policy_revision {
                            self.policy_cache.note_revision(revision);
                        }
                        tool_error(
                            id,
                            format!(
                                "{tool} is a write-gated tool and could not be held for approval \
                                 ({why}). It was not executed.",
                                why = refusal.message
                            ),
                        )
                    }
                }
            }
        }
    }
}

impl Interceptor {
    /// The gateway's own refusal of a write-gated call of `tool`, whose
    /// capability is `capability`: the tool capability, for `tool`, of the
    /// capability its rule names (`specs/Department-SaaS-Connectors.md` § "What each
    /// effect does to a connector call": "`denied` [...] The gateway already
    /// refuses it from its copy"): a tool error naming the capability and the
    /// key when the copy denies `(capability, write_gated)`, and nothing is
    /// sent to the server. `None` sends the call to the server as before.
    ///
    /// - **The rule's own capability only.** The gateway does not evaluate
    ///   `escalate` ("The server selects"), so a capability a condition
    ///   selects may be denied while the rule's own is not; the server's own
    ///   check refuses that call. This refusal is sound although a condition's
    ///   capability is not always as strict as the rule's (an admin entry on
    ///   the refinement can loosen it, APR-AREQ7, and a cap matches only its
    ///   exact name): while the server holds no trusted option values it
    ///   judges the call under the strictest effect of the rule's own
    ///   capability and every condition's, so a call whose rule's own
    ///   capability is `denied` is one the server refuses too. (Once trusted
    ///   option values exist, a call the server selects under a looser
    ///   refinement would be refused here and held there; the section must
    ///   settle that before they do.)
    /// - **No copy refuses nothing.** When the policy cannot be read, the call
    ///   is not refused on that account: the server decides it, as before the
    ///   policy layer. (A read-tier call fails closed instead, because the
    ///   copy is the only thing that decides it.)
    async fn denied_write(
        &self,
        id: &Value,
        tool: &str,
        capability: &str,
        source: &impl PolicySource,
    ) -> Option<LineAction> {
        let copy = self.policy_cache.fresh(source).await.ok()?;
        let decided = copy.effect(capability, WRITE_GATED_TIER)?;
        (decided.effect == Effect::Denied).then(|| {
            tool_error(
                id,
                format!(
                    "{tool} was not executed and not held for approval: the capability \
                     {capability} is denied in this session by the workspace's capability \
                     policy (revision {revision}, key {key}).",
                    revision = copy.revision(),
                    key = decided.key
                ),
            )
        })
    }

    /// The call-log record of a forwarded read of `tool` under `capability`,
    /// in the `session` context of this gateway's session with the effect
    /// `unattended`, decided by the copy at `revision`. Its time and outcome
    /// are filled in when the call ends.
    fn read_record(&self, tool: &str, capability: &str, revision: u64) -> CallRecord {
        CallRecord {
            session: self.session.clone(),
            extension: self.extension.clone(),
            tool: tool.to_string(),
            capability: capability.to_string(),
            tier: READ_ONLY_TIER.to_string(),
            context: ah_rest_api_contract::PolicyContext::Session.as_str().to_string(),
            effect: Effect::Unattended.as_str().to_string(),
            policy_revision: revision,
            time: String::new(),
            outcome: CallOutcome::TransportError,
        }
    }

    /// Decide a call of the read-tier `tool`, whose capability is
    /// `capability` (its tool capability: the one its entry names, with the
    /// connector and tool segments), from the copy of the session's
    /// effective policy (module docs).
    async fn on_read(
        &self,
        id: &Value,
        tool: &str,
        capability: &str,
        message: &Value,
        source: &impl PolicySource,
    ) -> LineAction {
        // The forwarded call is recorded when its answer comes, matched by
        // the id's JSON value ([`CallLog::answered`]): any id is forwarded, as
        // before the policy layer, and recorded. Every read is decided by the
        // copy of the session's policy: there is no gateway without a session
        // (§ "Every connector call has a session").
        //
        // Fail closed: without a copy (the policy could not be read) nothing
        // is forwarded as `unattended`.
        let copy = match self.policy_cache.fresh(source).await {
            Ok(copy) => copy,
            Err(why) => {
                return tool_error(
                    id,
                    format!(
                        "{tool} was not executed: {why}. A read-tier tool runs only when the \
                         session's capability policy makes its capability ({capability}) \
                         unattended."
                    ),
                );
            }
        };
        let revision = copy.revision();
        let Some(decided) = copy.effect(capability, READ_ONLY_TIER) else {
            return tool_error(
                id,
                format!(
                    "{tool} was not executed: the session's capability policy (revision \
                     {revision}) names no effect for the capability {capability} in the \
                     read_only tier, so it is not known to run unattended."
                ),
            );
        };
        // M8 slice C: under a third-party grant `unattended` is unavailable
        // to a connector call, so the effect that decides is `approval` or
        // `denied` (TPWI connector hosts rule 10; DSC M8 item 7).
        match connector_call_effect(decided.effect, &self.trust_class) {
            Effect::Unattended => {
                self.call_log
                    .forwarded(id.clone(), self.read_record(tool, capability, revision));
                LineAction::Forward(message.to_string())
            }
            Effect::Denied => tool_error(
                id,
                format!(
                    "{tool} was not executed: the capability {capability} is denied in this \
                     session by the workspace's capability policy (revision {revision}, key \
                     {key}).",
                    key = decided.key
                ),
            ),
            // Under a third-party grant the read is held or refused (rule
            // 10); it cannot be held yet, so it is refused, naming the rule.
            Effect::Approval if self.trust_class.third_party_no_store().is_some() => {
                third_party_read_refusal(
                    id,
                    tool,
                    capability,
                    (revision, decided.key.as_str(), decided.effect),
                )
            }
            // Holding a read for approval needs `POST /api/v1/proposals` to
            // accept a read-tier tool and the executor to run it with the
            // session credential (Department SaaS Connectors, open question
            // 4); neither is built, so the read is refused, never forwarded.
            Effect::Approval => tool_error(
                id,
                format!(
                    "{tool} was not executed: the capability {capability} needs approval in \
                     this session under the workspace's capability policy (revision \
                     {revision}, key {key}), and holding a read for approval is not built \
                     yet. An administrator can make it unattended in the capability policy.",
                    key = decided.key
                ),
            ),
        }
    }
}

/// The refusal of a read-tier call of `tool` (whose entry names `capability`)
/// in a session under a third-party grant (M8 slice C).
///
/// There every call to a department connector's tool is cross-service: it is
/// held for a first-party user's approval or refused, never run unattended
/// (the platform's Third-Party-Web-Integration.md § "Department SaaS connector
/// hosts through the out-of-uid broker", rule 10;
/// `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
/// connector hosts (M8)", item 7). Until a held read can be executed
/// (`POST /api/v1/proposals` accepts only write-gated tools) such a read is
/// refused, not forwarded. `(revision, key, effect)` is what the copy of the
/// session's policy decided.
fn third_party_read_refusal(
    id: &Value,
    tool: &str,
    capability: &str,
    (revision, key, effect): (u64, &str, Effect),
) -> LineAction {
    let policy = format!(
        " The workspace's capability policy (revision {revision}, key {key}) makes it \
         {effect}; under a third-party grant its effect is approval.",
        effect = effect.as_str()
    );
    tool_error(
        id,
        format!(
            "{tool} was not executed: this session runs under a third-party grant, where a call \
             to a department connector's tool is held for a first-party user's approval or \
             refused, never run unattended (Third-Party-Web-Integration.md, connector hosts \
             rule 10). Its capability {capability} is a read, and holding a read for approval \
             is not built yet (POST /api/v1/proposals accepts only write-gated tools), so the \
             call is refused.{policy}"
        ),
    )
}

/// The relay's half of `tools/list` filtering: the ids of the agent's pending
/// `tools/list` requests, and the policy that decides which listed tools the
/// agent is shown.
///
/// A tool is advertised exactly when [`evaluate_connector_tool`] classifies it
/// read-only or write-gated, so the list and the call decision cannot disagree.
pub struct ToolsListFilter {
    /// The connector Extension whose tools are listed: the connector segment
    /// of every tool capability the copy is keyed by.
    extension: String,
    policy: ConnectorPolicy,
    /// The copy of the session's effective policy: a read-tier tool it denies
    /// is not advertised. `None` for a filter that hides by the tiers alone.
    policy_cache: Option<Arc<PolicyCache>>,
    state: std::sync::Mutex<ListState>,
    /// For a wrapped upstream MCP server: the tools it lists are the vendor's,
    /// judged through this map instead of by name.
    wrapped: Option<Arc<WrappedTools>>,
    /// The drift of the latest answer, until the interceptor reports it.
    pending_drift: std::sync::Mutex<Option<String>>,
}

/// Which `tools/list` answers the relay is waiting for, keyed by
/// [`request_id_key`].
#[derive(Default)]
struct ListState {
    /// The agent's pending requests, oldest first, with the id as it was sent.
    pending: VecDeque<(String, Value)>,
    /// Requests already answered with an error because the connector wrote a
    /// line the gateway could not read while they were pending (it was taken
    /// as the oldest one's answer). If their real answer comes after all, it is
    /// dropped rather than relayed: nothing unfiltered reaches the agent. At
    /// most [`MAX_PENDING_TOOLS_LISTS`], oldest forgotten first.
    withheld: VecDeque<String>,
}

impl ListState {
    fn is_idle(&self) -> bool {
        self.pending.is_empty() && self.withheld.is_empty()
    }

    fn take_pending(&mut self, key: &str) -> Option<Value> {
        let at = self.pending.iter().position(|(pending, _)| pending == key)?;
        self.pending.remove(at).map(|(_, id)| id)
    }

    fn take_withheld(&mut self, key: &str) -> bool {
        let at = self.withheld.iter().position(|withheld| withheld == key);
        at.and_then(|at| self.withheld.remove(at)).is_some()
    }

    /// Answer the oldest pending request with an error (`why`) and remember
    /// its id, so a later answer to it is dropped.
    fn withhold_oldest(&mut self, why: &str) -> Vec<String> {
        let Some((key, id)) = self.pending.pop_front() else {
            return Vec::new();
        };
        if self.withheld.len() >= MAX_PENDING_TOOLS_LISTS {
            self.withheld.pop_front();
        }
        self.withheld.push_back(key);
        vec![withheld(&id, why)]
    }
}

/// What the relay writes to the agent for one line the server wrote.
#[derive(Debug, PartialEq, Eq)]
pub enum Relay<'a> {
    /// The line as the server wrote it (without its line terminator).
    Unchanged(&'a [u8]),
    /// These lines instead: a filtered `tools/list` answer, or errors that
    /// replace answers the gateway could not filter.
    Replaced(Vec<String>),
}

/// The only part of a listed tool the filter reads: its `name`. Unknown fields
/// are ignored; a duplicate `name` is an error (so the tool is hidden), because
/// two parsers could otherwise read two different names.
#[derive(serde::Deserialize)]
struct ListedTool {
    name: String,
}

/// The key under which a request id is matched with its answer.
///
/// JSON-RPC ids are strings or integers
/// (<https://www.jsonrpc.org/specification#request_object>), and an MCP client
/// may match an answer loosely: the TypeScript SDK looks the handler up by
/// `Number(response.id)`. So an integer, an integral float (`1.0`) and a string
/// whose numeric value is that integer (`"1"`, `" 1 "`, `"0x1"`, `""` as 0) all
/// share one key: the agent cannot have two pending lists that one answer could
/// satisfy, and an answer cannot escape the filter by respelling the id. Any
/// other string keys as itself; `null`, booleans, arrays and objects key as
/// nothing (they are never matched).
fn request_id_key(id: &Value) -> Option<String> {
    fn integral(value: f64) -> Option<String> {
        // 2^53: beyond it a float no longer names one integer.
        (value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0)
            .then(|| format!("n:{}", value as i64))
    }
    match id {
        Value::Number(number) => number
            .as_i64()
            .map(|n| format!("n:{n}"))
            .or_else(|| number.as_u64().map(|n| format!("n:{n}")))
            .or_else(|| number.as_f64().and_then(integral)),
        Value::String(text) => {
            // `Number()` trims ECMAScript white space and line terminators;
            // `char::is_whitespace` covers all of them except U+FEFF
            // (<https://tc39.es/ecma262/#sec-tonumber-applied-to-the-string-type>).
            let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            let radix = [
                ("0x", 16),
                ("0X", 16),
                ("0o", 8),
                ("0O", 8),
                ("0b", 2),
                ("0B", 2),
            ]
            .iter()
            .find_map(|(prefix, radix)| trimmed.strip_prefix(prefix).map(|rest| (rest, *radix)));
            let numeric = if trimmed.is_empty() {
                Some("n:0".to_string())
            } else if let Some((digits, radix)) = radix {
                u64::from_str_radix(digits, radix).ok().map(|n| format!("n:{n}"))
            } else {
                trimmed.parse::<f64>().ok().and_then(integral)
            };
            Some(numeric.unwrap_or_else(|| format!("s:{text}")))
        }
        _ => None,
    }
}

/// A JSON-RPC error answering the request `id`.
fn error_line(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

/// The line without the trailing terminators the relay writes itself.
fn without_terminator(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., b'\r' | b'\n'] = bytes {
        bytes = rest;
    }
    bytes
}

impl ToolsListFilter {
    /// A filter for `policy`, of the connector Extension `extension`, that
    /// also hides the tools the copy in `policy_cache` denies (the copy is
    /// keyed by tool capability, which names the connector).
    pub fn with_policy_cache(
        extension: String,
        policy: ConnectorPolicy,
        policy_cache: Arc<PolicyCache>,
    ) -> Self {
        Self {
            extension,
            policy,
            policy_cache: Some(policy_cache),
            state: std::sync::Mutex::new(ListState::default()),
            wrapped: None,
            pending_drift: std::sync::Mutex::new(None),
        }
    }

    /// Forgets what the wrapped server's last list allowed, if the filter has one.
    fn forget_wrapped(&self) {
        if let Some(wrapped) = &self.wrapped {
            wrapped.forget();
        }
    }

    /// This filter for a wrapped upstream MCP server.
    fn with_wrapped_state(mut self, wrapped: Arc<WrappedTools>) -> Self {
        self.wrapped = Some(wrapped);
        self
    }

    /// The drift report of the latest answer, once: `None` when there is
    /// none or it was taken.
    fn take_drift_report(&self) -> Option<String> {
        self.pending_drift.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ListState> {
        // A poisoned lock only means a panic elsewhere; the state is still valid.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the connector may list `tool` to the agent: a read-only or
    /// write-gated tool, unless the last copy of the session's policy denies
    /// its entry's or rule's own capability in its tier
    /// (`specs/Department-SaaS-Connectors.md` § "What each effect does to a
    /// connector call": "`denied`: the tool is removed from `tools/list`").
    /// The section says so for a read; a write-gated tool the copy denies is
    /// hidden the same way, since every call of it is refused (a write-gated
    /// tool denied only under an `escalate` capability stays listed: the
    /// gateway does not select).
    pub fn advertises(&self, tool: &str) -> bool {
        // The copy is keyed by the tool capability of the entry's or rule's
        // own capability (`specs/Department-SaaS-Connectors.md` § "Capability
        // sets", "Each operation's capability").
        let denied = |capability: &str, tier: &str| {
            let capability = operation_capability(&self.extension, capability, tool);
            self.policy_cache.as_ref().and_then(|cache| cache.last()).is_some_and(|copy| {
                copy.effect(&capability, tier)
                    .is_some_and(|decided| decided.effect == Effect::Denied)
            })
        };
        match evaluate_connector_tool(&self.policy, tool) {
            ConnectorToolDecision::ReadOnly(entry) => !denied(&entry.capability, READ_ONLY_TIER),
            ConnectorToolDecision::WriteGated(rule) => !denied(&rule.capability, WRITE_GATED_TIER),
            ConnectorToolDecision::Forbidden(_) => false,
        }
    }

    /// Record the agent's `tools/list` request `id` as pending. Refused, so the
    /// request is not forwarded, when the id is not a string or an integer, is
    /// already pending, or [`MAX_PENDING_TOOLS_LISTS`] are.
    fn register(&self, id: &Value) -> std::result::Result<(), String> {
        let integer = id.as_i64().is_some() || id.as_u64().is_some();
        let key = match request_id_key(id) {
            Some(key) if id.is_string() || integer => key,
            _ => return Err("tools/list needs a string or integer id".to_string()),
        };
        let mut state = self.state();
        if state.pending.iter().any(|(pending, _)| *pending == key) {
            return Err(format!(
                "a tools/list with the id {id} is already pending: wait for its answer"
            ));
        }
        if state.pending.len() >= MAX_PENDING_TOOLS_LISTS {
            return Err(format!(
                "{MAX_PENDING_TOOLS_LISTS} tools/list requests are already pending: wait for \
                 their answers"
            ));
        }
        // An id reused after it was withheld names this new request now: its
        // answer is filtered, not dropped.
        state.take_withheld(&key);
        state.pending.push_back((key, id.clone()));
        Ok(())
    }

    /// Decide what reaches the agent for one line (as [`read_bounded_line`]
    /// read it) from the connector's MCP server.
    ///
    /// While no `tools/list` is pending (or withheld) the line is not parsed at
    /// all. Otherwise a response object whose id is pending is that list's
    /// answer and is filtered ([`Self::filter_answer`]), one whose id was
    /// withheld is dropped, and any other line is relayed unchanged. A line
    /// that could be an answer but cannot be read (not UTF-8, not JSON, over
    /// the limit) is dropped and taken as the oldest pending list's answer,
    /// which gets an error instead; a batch carrying a pending answer is
    /// dropped and each list it answers gets an error.
    pub fn on_server_line<'a>(&self, read: &'a BoundedLine) -> Relay<'a> {
        let mut state = self.state();
        let bytes = match read {
            BoundedLine::Line(bytes) => without_terminator(bytes),
            // An over-limit line was not kept, so there are no bytes to relay.
            // (The caller stops at the end; it has nothing to relay either.)
            BoundedLine::TooLong | BoundedLine::End => {
                if state.pending.is_empty() {
                    return Relay::Replaced(vec![error_json(
                        INTERNAL_ERROR,
                        "the connector's MCP server sent a message larger than the gateway relays",
                    )]);
                }
                return Relay::Replaced(
                    state.withhold_oldest("it is larger than the gateway relays"),
                );
            }
        };
        if state.is_idle() {
            return Relay::Unchanged(bytes);
        }
        let parsed = std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(text).ok().map(|value| (text, value)));
        let Some((text, message)) = parsed else {
            if state.pending.is_empty() {
                return Relay::Unchanged(bytes);
            }
            return Relay::Replaced(state.withhold_oldest(
                "the connector's MCP server wrote a line that is not JSON while it was pending",
            ));
        };
        match &message {
            Value::Object(_) => {
                let Some(key) = answered_key(&message) else {
                    return Relay::Unchanged(bytes);
                };
                if let Some(id) = state.take_pending(&key) {
                    drop(state);
                    Relay::Replaced(vec![self.filter_answer(text, &id)])
                } else if state.take_withheld(&key) {
                    // Already answered with an error: the late answer is dropped.
                    Relay::Replaced(Vec::new())
                } else {
                    Relay::Unchanged(bytes)
                }
            }
            Value::Array(batch) => {
                let mut replies = Vec::new();
                let mut answers_a_list = false;
                for key in batch.iter().filter_map(answered_key) {
                    if let Some(id) = state.take_pending(&key) {
                        answers_a_list = true;
                        self.forget_wrapped();
                        replies.push(withheld(
                            &id,
                            "the connector answered it inside a batch, which the gateway does \
                             not filter",
                        ));
                    } else if state.take_withheld(&key) {
                        answers_a_list = true;
                    }
                }
                if answers_a_list {
                    Relay::Replaced(replies)
                } else {
                    Relay::Unchanged(bytes)
                }
            }
            _ => Relay::Unchanged(bytes),
        }
    }

    /// The connector's answer `text` to the pending `tools/list` `id`, as the
    /// agent may see it: the same message with `result.tools` holding only the
    /// advertised tools, each exactly as the connector wrote it. The connector's
    /// own error answer is relayed as written (it lists nothing). Anything
    /// else is replaced by an error.
    fn filter_answer(&self, text: &str, id: &Value) -> String {
        self.filtered(text).unwrap_or_else(|why| {
            // A list withheld here was never judged, and the agent never saw
            // it: the allowed set of an earlier list must not outlive it.
            self.forget_wrapped();
            withheld(id, &why)
        })
    }

    fn filtered(&self, text: &str) -> std::result::Result<String, String> {
        // Raw values keep each part exactly as written. A duplicate key keeps
        // its last value here, and what is written out is this map, so the
        // agent sees only the parts that were filtered.
        let mut message: BTreeMap<String, Box<RawValue>> =
            serde_json::from_str(text).map_err(|err| format!("it is not a JSON object ({err})"))?;
        let Some(result) = message.get("result") else {
            return if message.contains_key("error") {
                Ok(text.to_string())
            } else {
                Err("it has neither a result nor an error".to_string())
            };
        };
        if message.contains_key("error") {
            return Err("it has both a result and an error".to_string());
        }
        let mut result: BTreeMap<String, Box<RawValue>> = serde_json::from_str(result.get())
            .map_err(|_| "its result is not an object".to_string())?;
        let tools = result.get("tools").ok_or("its result.tools is missing")?;
        let tools: Vec<Box<RawValue>> = serde_json::from_str(tools.get())
            .map_err(|_| "its result.tools is not an array".to_string())?;
        if let Some(wrapped) = &self.wrapped {
            // The map is judged on the whole list: a page of it would look like
            // a drift, so a paginated list is withheld.
            if result.get("nextCursor").is_some_and(|cursor| cursor.get().trim() != "null") {
                return Err(
                    "a wrapped server's tools/list is paginated, which the gateway \
                            does not support"
                        .to_string(),
                );
            }
            let objects: Vec<Value> = tools
                .iter()
                .filter_map(|tool| serde_json::from_str::<Value>(tool.get()).ok())
                .filter(Value::is_object)
                .collect();
            match wrapped.observe(&objects) {
                Ok(Some(drift)) => {
                    *self.pending_drift.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(drift_report(wrapped.server(), &drift));
                }
                Ok(None) => {}
                Err(why) => {
                    return Err(format!(
                        "the wrapped server's tool list cannot be assessed ({why})"
                    ));
                }
            }
        }
        let kept: Vec<Box<RawValue>> = tools
            .into_iter()
            .filter(|tool| {
                // Only an object with one string `name` can be classified (a
                // derived struct would also accept the array `["name"]`).
                tool.get().trim_start().starts_with('{')
                    && serde_json::from_str::<ListedTool>(tool.get()).is_ok_and(
                        |listed| match &self.wrapped {
                            None => self.advertises(&listed.name),
                            Some(wrapped) => match wrapped.lookup(&listed.name) {
                                Lookup::Operation(operation) => self.advertises(&operation),
                                Lookup::Held | Lookup::NotListed => false,
                            },
                        },
                    )
            })
            .collect();
        let encoding = |err: serde_json::Error| err.to_string();
        result.insert("tools".to_string(), to_raw_value(&kept).map_err(encoding)?);
        message.insert(
            "result".to_string(),
            to_raw_value(&result).map_err(encoding)?,
        );
        serde_json::to_string(&message).map_err(encoding)
    }
}

/// The id key of the request `message` answers, if it is shaped as a
/// response: a JSON object with an id and a `result` or an `error`, or no
/// `method`. A server request or notification that happens to reuse an id (it
/// has a `method` and neither) answers nothing.
fn answered_key(message: &Value) -> Option<String> {
    let object = message.as_object()?;
    let response = object.contains_key("result")
        || object.contains_key("error")
        || !object.contains_key("method");
    response.then(|| object.get("id").and_then(request_id_key)).flatten()
}

/// The error that replaces an answer to the `tools/list` `id` the gateway
/// would not relay.
fn withheld(id: &Value, why: &str) -> String {
    error_line(
        id,
        INTERNAL_ERROR,
        &format!("the connector's tools/list answer was withheld: {why}"),
    )
}

/// The server-backed sink: `POST /api/v1/proposals`.
pub struct RestProposalSink {
    target: crate::rest_cli::RestTarget,
}

impl ProposalSink for RestProposalSink {
    async fn hold(
        &self,
        request: CreateProposalRequest,
    ) -> std::result::Result<CreateProposalResponse, HoldRefusal> {
        self.target
            .rest_client()
            .create_proposal(&request)
            .await
            .map_err(|err| hold_refusal(&err))
    }
}

/// The refusal of `POST /api/v1/proposals` as the agent is told it, with the
/// policy revision a problem document carried in its `errors`
/// ([`ah_rest_api_contract::POLICY_REVISION_MEMBER`]).
pub fn hold_refusal(error: &ah_rest_client::RestClientError) -> HoldRefusal {
    let policy_revision = match error {
        ah_rest_client::RestClientError::ServerError { details, .. } => {
            ah_rest_api_contract::problem_policy_revision(details)
        }
        _ => None,
    };
    HoldRefusal {
        message: crate::rest_cli::describe_rest_client_error(error),
        policy_revision,
    }
}

impl PolicySource for RestProposalSink {
    async fn effective_policy(
        &self,
        session_id: &str,
    ) -> std::result::Result<SessionEffectivePolicy, String> {
        self.target
            .rest_client()
            .session_capability_policy(session_id)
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
    /// The requesting session (required): its capability policy decides the
    /// read-tier calls and every held proposal is bound to it (the server
    /// takes the workspace from it). Without a non-blank one the gateway
    /// refuses to start, naming the connector
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    /// The session's trust class (`trusted-local` | `third-party-no-store`).
    /// The grant marker in this process's environment (`AH_THIRD_PARTY_GRANT`)
    /// is a floor: without the flag it decides, and `trusted-local` under a
    /// grant refuses to start. Under `third-party-no-store` a tool call whose
    /// arguments carry an `[AH_TKN_…]` placeholder is refused, and so is every
    /// read-tier call (a connector call there is held or refused, never run
    /// unattended)
    #[arg(long, value_name = "CLASS")]
    pub session_trust_class: Option<String>,
    /// The session's state directory, where the call log of the read-tier
    /// calls the gateway forwards is appended (`connector-calls.jsonl`).
    /// Absent, `<Agent Harbor state>/connector-gateway/<session>`. Taken from
    /// this flag only, never from `AH_SESSION_STATE_DIR`: that variable names
    /// the session's private state directory, which must not reach the
    /// agent's sandbox the gateway runs in
    /// (`crates/ah-agents/src/safety_permission_prompt.rs`)
    #[arg(long, value_name = "DIR", hide = true)]
    pub session_state_dir: Option<std::path::PathBuf>,
    /// The connector's real MCP server command and arguments
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// The session a gateway for the connector `extension` runs for: `session`
/// without surrounding blanks, refused (naming the connector) when it is
/// missing or blank (`specs/Department-SaaS-Connectors.md` § "Every connector
/// call has a session", item 2). A connector call always belongs to a known
/// session: the session's capability policy decides its reads and its
/// write-gated calls are held for it, so a gateway without one could only
/// forward calls no policy decided.
pub fn require_gateway_session(extension: &str, session: Option<&str>) -> Result<String> {
    match session.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Ok(id.to_string()),
        None => bail!(
            "refusing to start the connector gateway for '{extension}': it needs the Agent \
             Harbor session its calls belong to (--session <ID>, not blank). The session's \
             capability policy decides every read-tier call and every write-gated call is held \
             for it, so the connector's server is not started without one"
        ),
    }
}

/// The `[connector_policy]` of the installed or built-in connector `name`.
/// Refuses (rather than passing everything through) when there is none: a
/// gateway with no policy would be no gateway.
pub fn load_connector_policy(name: &str) -> Result<ConnectorPolicy> {
    load_connector(name).map(|(policy, _)| policy)
}

/// [`load_connector_policy`], together with whether `name` resolved to a
/// built-in Extension or an installed one (which shadows a built-in of the
/// same name). The origin decides where the connector's server program is
/// found ([`ah_extensions::gateway_launch::resolve_connector_server`]).
pub fn load_connector(name: &str) -> Result<(ConnectorPolicy, ConnectorOrigin)> {
    let (manifest, origin) = load_connector_manifest(name)?;
    let policy = manifest
        .connector_policy
        .with_context(|| format!("Extension '{name}' declares no [connector_policy]"))?;
    Ok((policy, origin))
}

/// The manifest of the connector `name` and where it resolved
/// ([`load_connector`]).
pub fn load_connector_manifest(
    name: &str,
) -> Result<(ah_extensions::ExtensionManifest, ConnectorOrigin)> {
    let store =
        InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots());
    let (manifest, source) = store
        .layered()
        .resolve(name)?
        .with_context(|| format!("Extension '{name}' is not installed"))?;
    if !manifest.has_category(ah_extensions::SAAS_CONNECTOR_CATEGORY) {
        bail!("Extension '{name}' is not a saas-connector, so it has no tool policy to enforce");
    }
    let origin = match source {
        ExtensionSource::Builtin(_) => ConnectorOrigin::BuiltIn,
        ExtensionSource::Installed(_) => ConnectorOrigin::Installed,
    };
    Ok((manifest, origin))
}

/// The wrapped-server state of `manifest`, when its stdio server is a wrapped
/// upstream MCP server (a `[[gate_mcp_tools]]` entry names it); `None` for any
/// other connector.
pub fn wrapped_tools_of(manifest: &ah_extensions::ExtensionManifest) -> Option<WrappedTools> {
    manifest.mcp_servers.iter().find_map(|server| {
        let map = ah_extensions::gate_mcp::ToolMap::for_server(manifest, &server.name);
        (!map.is_empty()).then(|| WrappedTools::new(server.name.clone(), map))
    })
}

/// The program the gateway starts for the connector `extension` whose server
/// command is `program`: a built-in connector's bare `ah-mcp-connector` only
/// beside this `ah` executable, anything else as given
/// (`specs/Department-SaaS-Connectors.md` § The connector server, decision S).
fn connector_server_program(
    extension: &str,
    origin: ConnectorOrigin,
    program: &str,
) -> Result<std::path::PathBuf> {
    // Only a built-in connector's server is looked for beside `ah`; an
    // installed Extension's command keeps the ordinary resolution, which
    // needs no executable.
    let ah = match origin {
        ConnectorOrigin::BuiltIn => std::env::current_exe().context(
            "finding this `ah` executable, beside which a built-in connector's server is",
        )?,
        ConnectorOrigin::Installed => std::path::PathBuf::new(),
    };
    Ok(resolve_connector_server(extension, origin, program, &ah)?)
}

type SharedOut = Arc<Mutex<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>>;

async fn write_line(out: &SharedOut, line: &str) -> std::io::Result<()> {
    write_bytes(out, line.as_bytes()).await
}

/// Write one line (`bytes` and a `\n`) under the lock every writer takes, so
/// the agent never sees two messages interleaved.
async fn write_bytes(out: &SharedOut, bytes: &[u8]) -> std::io::Result<()> {
    let mut out = out.lock().await;
    out.write_all(bytes).await?;
    out.write_all(b"\n").await?;
    out.flush().await
}

impl GatewayArgs {
    /// Run the proxy until the agent closes its side or the server exits;
    /// returns the real server's exit status.
    pub async fn run(self, config: &ConfigResult) -> Result<std::process::ExitStatus> {
        // Decided first, before the policy, the daemon or the server: a class
        // the floor refuses refuses the gateway.
        let trust_class = resolve_session_trust_class(
            self.session_trust_class.as_deref(),
            third_party_grant_presence_from_env(),
        )
        .map_err(|refusal| anyhow::anyhow!("refusing to start the connector gateway: {refusal}"))?;
        // § "Every connector call has a session", item 2: before the
        // connector is loaded or its server started, so nothing is forwarded.
        let session = require_gateway_session(&self.extension, self.session.as_deref())?;
        let (manifest, origin) = load_connector_manifest(&self.extension)?;
        let wrapped = wrapped_tools_of(&manifest);
        let policy = manifest.connector_policy.with_context(|| {
            format!(
                "Extension '{}' declares no [connector_policy]",
                self.extension
            )
        })?;
        // Before the daemon is reached, so a built-in connector whose server
        // did not ship beside `ah` is refused without side effects.
        let (program, arguments) = self.command.split_first().context("no server command given")?;
        let program = connector_server_program(&self.extension, origin, program)?;
        let target = self.rest.client_or_start_local_daemon(&config.config).await?;
        let mut interceptor = Interceptor::new(self.extension.clone(), policy, &session)?
            .with_trust_class(trust_class);
        if let Some(wrapped) = wrapped {
            interceptor = interceptor.with_wrapped(wrapped);
        }
        // The call log's directory: the one the launch names, else the
        // session's own under the state root.
        let state_dir = match self.session_state_dir.clone() {
            Some(dir) => dir,
            None => super::gateway_policy::default_state_dir(
                &crate::agent::start::ah_managed_state_root()?,
                &session,
            ),
        };
        let interceptor =
            interceptor.with_call_log(state_dir.join(super::gateway_policy::CALL_LOG_FILE));
        let sink = RestProposalSink { target };
        // At start: read the session's effective policy. A read that fails is
        // logged, and the read-tier calls are refused until one succeeds.
        let _ = interceptor.policy_cache().fresh(&sink).await;
        run_proxy(
            &interceptor,
            &sink,
            &program,
            arguments,
            tokio::io::stdin(),
            tokio::io::stdout(),
        )
        .await
    }
}

/// The command that starts the connector's server `program` with
/// `arguments`: the gateway's own environment, which the session's launch gave
/// it, without [`APPROVED_CALL_ENV`]. Only the approved-call executor
/// (`ah extensions connector-call`, never behind a gateway) starts a server
/// with that variable; a session's connector server never has it, whatever
/// the agent's environment holds (an operator shell that exported it, a task's
/// environment, an agent that set it for its MCP servers), so a built-in
/// connector behind the gateway never runs a write
/// (`specs/Department-SaaS-Connectors.md` § Finance connector handlers,
/// "Approved execution").
fn server_command(program: &std::ffi::OsStr, arguments: &[String]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.args(arguments).env_remove(APPROVED_CALL_ENV);
    command
}

/// Spawn `program` and proxy between `agent_in`/`agent_out` and it.
///
/// `program` is spawned as given: [`GatewayArgs::run`] has already resolved a
/// built-in connector's server to the file beside `ah` (decision S), and a
/// bare name here is looked up on `PATH`.
///
/// Split out of [`GatewayArgs::run`] so tests can drive it over pipes.
pub async fn run_proxy(
    interceptor: &Interceptor,
    sink: &(impl ProposalSink + PolicySource),
    program: impl AsRef<std::ffi::OsStr>,
    arguments: &[String],
    agent_in: impl tokio::io::AsyncRead + Unpin,
    agent_out: impl tokio::io::AsyncWrite + Send + Unpin + 'static,
) -> Result<std::process::ExitStatus> {
    let program = program.as_ref();
    let mut child = server_command(program, arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| {
            format!(
                "starting the connector's MCP server `{}`",
                program.to_string_lossy()
            )
        })?;
    let mut server_in = child.stdin.take().context("server stdin")?;
    let server_out = child.stdout.take().context("server stdout")?;
    let out: SharedOut = Arc::new(Mutex::new(Box::new(agent_out)));

    // The server's output reaches the agent one whole line at a time, under the
    // same lock the proxy's own replies take, read with the same bound as the
    // agent's. Every line is relayed as written except an answer to a pending
    // `tools/list`, which is filtered (or replaced by an error).
    let relay_out = Arc::clone(&out);
    let filter = interceptor.tools_list_filter();
    let call_log = interceptor.call_log();
    let relay_log = Arc::clone(&call_log);
    let relay = tokio::spawn(async move {
        let mut lines = BufReader::new(server_out);
        loop {
            let read = match read_bounded_line(&mut lines, MAX_LINE_BYTES).await {
                Ok(BoundedLine::End) | Err(_) => break,
                Ok(read) => read,
            };
            record_answers(&relay_log, &read);
            let written = match filter.on_server_line(&read) {
                Relay::Unchanged(bytes) => write_bytes(&relay_out, bytes).await,
                Relay::Replaced(replies) => {
                    let mut written = Ok(());
                    for reply in replies {
                        written = write_line(&relay_out, &reply).await;
                        if written.is_err() {
                            break;
                        }
                    }
                    written
                }
            };
            if written.is_err() {
                break;
            }
        }
    });

    let forwarded = forward_agent_lines(interceptor, sink, agent_in, &mut server_in, &out).await;
    if forwarded.is_err() {
        // The proxy stops on this error: the server is not waited for.
        let _ = child.start_kill();
    }
    // The agent closed its side: let the server finish and flush its output.
    drop(server_in);
    let status = child.wait().await.context("waiting for the connector's MCP server");
    let _ = relay.await;
    // A forwarded call the connector never answered ends here.
    call_log.finish();
    forwarded?;
    status
}

/// The connector's answers among the line `read`: each ends the forwarded
/// read-tier call it answers, in the call log. Parsed only while a call
/// waits.
fn record_answers(call_log: &CallLog, read: &BoundedLine) {
    if !call_log.has_pending() {
        return;
    }
    let BoundedLine::Line(bytes) = read else {
        return;
    };
    let Ok(message) = serde_json::from_slice::<Value>(without_terminator(bytes)) else {
        return;
    };
    let answers = match &message {
        Value::Array(batch) => batch.iter().collect(),
        other => vec![other],
    };
    for answer in answers {
        let response = answer.as_object().is_some_and(|object| {
            object.contains_key("result")
                || object.contains_key("error")
                || !object.contains_key("method")
        });
        if let Some(id) = answer.get("id").filter(|_| response) {
            call_log.answered(id, answer);
        }
    }
}

/// Read the agent's lines until it closes its side, and forward or answer each
/// as the interceptor decides.
async fn forward_agent_lines(
    interceptor: &Interceptor,
    sink: &(impl ProposalSink + PolicySource),
    agent_in: impl tokio::io::AsyncRead + Unpin,
    server_in: &mut tokio::process::ChildStdin,
    out: &SharedOut,
) -> Result<()> {
    let mut agent = BufReader::new(agent_in);
    loop {
        let bytes = match read_bounded_line(&mut agent, MAX_LINE_BYTES)
            .await
            .context("reading the agent's message")?
        {
            BoundedLine::End => break,
            BoundedLine::TooLong => {
                write_line(
                    out,
                    &error_json(
                        INVALID_REQUEST,
                        "the message is larger than the gateway accepts",
                    ),
                )
                .await?;
                continue;
            }
            BoundedLine::Line(bytes) => bytes,
        };
        // A line that is not UTF-8 cannot be JSON: that one message is refused
        // and the proxy goes on with the next.
        let Ok(line) = String::from_utf8(bytes) else {
            write_line(
                out,
                &error_json(PARSE_ERROR, "the message is not valid UTF-8"),
            )
            .await?;
            continue;
        };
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
            LineAction::Reply(reply) => write_line(out, &reply).await?,
            LineAction::Drop => {}
        }
    }
    Ok(())
}

/// One line read by [`read_bounded_line`] (from the agent, or from the
/// connector's MCP server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedLine {
    /// The writer closed its side.
    End,
    /// A line (with its `\n`, when it had one), at most the limit long.
    Line(Vec<u8>),
    /// A line longer than the limit. It was read to its end and discarded
    /// without being held in memory.
    TooLong,
}

/// Read one `\n`-terminated line of at most `max` bytes (the terminator not
/// counted) from `reader`.
///
/// The limit is enforced **while reading**: a line that grows past `max` stops
/// being buffered at once, and the rest of it is consumed and dropped up to its
/// terminator, so neither the agent nor the connector can make the gateway hold
/// an unbounded line in memory. The bytes are returned as read; whether they
/// are UTF-8 is the caller's question.
pub async fn read_bounded_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    max: usize,
) -> std::io::Result<BoundedLine> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(match (too_long, line.is_empty()) {
                (true, _) => BoundedLine::TooLong,
                (false, true) => BoundedLine::End,
                (false, false) => BoundedLine::Line(line),
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let content = newline.unwrap_or(available.len());
        if !too_long {
            if line.len() + content > max {
                too_long = true;
                line = Vec::new();
            } else {
                let take = newline.map_or(content, |at| at + 1);
                line.extend_from_slice(&available[..take]);
            }
        }
        let used = newline.map_or(available.len(), |at| at + 1);
        reader.consume(used);
        if newline.is_some() {
            return Ok(if too_long {
                BoundedLine::TooLong
            } else {
                BoundedLine::Line(line)
            });
        }
    }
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
    //! Two stand-ins, and why:
    //!
    //! - The proposal sink is a recorder: the claim here is what the
    //!   interceptor sends and answers; holding a proposal for real (artifact,
    //!   ledger, escalation) is `ah-extensions`' and the server's, tested there
    //!   and in `tests/connector_gateway_cli.rs` end to end.
    //! - The same recorder is the gateway's policy endpoint
    //!   (`GET /api/v1/sessions/{id}/capability-policy`): it answers the
    //!   session's effective policy computed by the generic layer's own
    //!   resolution (`ah_rest_api_contract::effective_effects`) over the
    //!   registry the server builds (with its capability sets) from the test
    //!   manifests, under `standard` and the admin entries a test sets, each
    //!   admitted as a route write admits it, and it counts the reads. The claims here
    //!   are what the gateway does with each effect, when it reads the policy
    //!   again and how it fails closed, which need the effects, the revision
    //!   and a failing read under the test's control; a real server answering
    //!   this route is the end-to-end test's (`tests/connector_gateway_cli.rs`),
    //!   and the route itself is the server's (`approval_requests.rs`).
    //! - The clock is a manual one ([`ManualClock`]), so the 30-second rule is
    //!   tested without waiting 30 seconds.
    //! - The connector's stdio MCP server is a shell script ([`STUB_CONNECTOR`])
    //!   that logs every line it receives and answers each request. The claims
    //!   under test are which calls reach the connector and that its answers
    //!   reach the agent unchanged, which only a recording process on the other
    //!   side of the real pipes can show; a real connector is M4's. The proxy
    //!   itself ([`run_proxy`]) is the production one.
    //! - For `tools/list` filtering (M7a) the connector is a second shell
    //!   script ([`SCRIPTED_CONNECTOR`]) that writes, for each request, bytes
    //!   the test chose: malformed and over-limit answers, out-of-order
    //!   answers, unsolicited lines. Only a process writing exactly those bytes
    //!   to the real pipe can show what the relay does with them, and the
    //!   byte-for-byte checks need the connector's exact output.
    //!
    //! The M7a tests log what each side saw to their own file under
    //! `target/test-logs/ah-cli/unit/` (`crate::unit_test_log`).

    use std::sync::Mutex;

    use ah_extensions::test_support::{
        MERCURY_TREASURY_TOML, STRIPE_FINANCE_TOML, connector_policy,
    };
    use ah_rest_api_contract::{PolicyEffects, PolicyEntry, PolicyRef, Preset, effective_effects};

    use super::*;
    use crate::unit_test_log::UnitLog;

    #[derive(Default)]
    struct RecordingSink {
        held: Mutex<Vec<CreateProposalRequest>>,
        fail: bool,
        /// The admin's entries of the session's workspace policy, over
        /// `standard` (none: `standard` alone).
        entries: Mutex<Vec<(String, PolicyEntry)>>,
        /// The connectors the server's registry is built from (none: the
        /// test manifests of `stripe-finance` and `mercury-brex-treasury`).
        connectors: Mutex<Option<Vec<ah_extensions::ExtensionManifest>>>,
        /// The policy revision the server answers with.
        revision: Mutex<u64>,
        /// The policy cannot be read (as for a session the server does not
        /// know).
        policy_unreadable: Mutex<bool>,
        /// The sessions whose policy was read, one per read.
        policy_reads: Mutex<Vec<String>>,
        /// The server refuses every hold as `403` `capability-denied`,
        /// carrying this policy revision.
        refuse: Mutex<Option<u64>>,
    }

    impl RecordingSink {
        fn with_entries(entries: &[(&str, Effect)]) -> Self {
            let sink = Self::default();
            sink.set_policy(entries, 1);
            sink
        }

        fn set_policy(&self, entries: &[(&str, Effect)], revision: u64) {
            *self.entries.lock().unwrap() = entries
                .iter()
                .map(|(key, effect)| (key.to_string(), PolicyEntry::effect(*effect)))
                .collect();
            *self.revision.lock().unwrap() = revision;
        }

        /// A sink whose server serves `connectors` and whose policy holds the
        /// admin `entries` as written (JSON), at revision 1.
        fn serving(connectors: Vec<ah_extensions::ExtensionManifest>, entries: Value) -> Self {
            let sink = Self::default();
            *sink.connectors.lock().unwrap() = Some(connectors);
            let entries: PolicyEffects = serde_json::from_value(entries).expect("policy entries");
            *sink.entries.lock().unwrap() = entries.into_iter().collect();
            *sink.revision.lock().unwrap() = 1;
            sink
        }

        fn reads(&self) -> usize {
            self.policy_reads.lock().unwrap().len()
        }
    }

    /// The effective policy of `session` at `revision`: `standard` with the
    /// admin `entries`, resolved by the generic layer over the registry the
    /// server builds from `connectors` (by default the test manifests), with
    /// its capability sets. Each entry keyed by a set gets the `admitted` a
    /// route write that creates it gives it (`fill_admitted_on_create`),
    /// unless it names its own.
    fn effective_policy(
        session: &str,
        revision: u64,
        entries: &[(String, PolicyEntry)],
        connectors: Option<Vec<ah_extensions::ExtensionManifest>>,
    ) -> SessionEffectivePolicy {
        let manifests: Vec<ah_extensions::ExtensionManifest> = connectors.unwrap_or_else(|| {
            [STRIPE_FINANCE_TOML, MERCURY_TREASURY_TOML]
                .iter()
                .map(|text| toml::from_str(text).expect("manifest"))
                .collect()
        });
        let registry =
            ah_extensions::connector_capability::capability_set_registry(manifests.iter())
                .expect("registry");
        let mut effects: PolicyEffects = entries.iter().cloned().collect();
        let named: std::collections::BTreeSet<String> = entries
            .iter()
            .filter(|(_, entry)| entry.admitted.is_some())
            .map(|(key, _)| key.clone())
            .collect();
        ah_rest_api_contract::fill_admitted_on_create(
            &registry,
            &PolicyEffects::new(),
            &mut effects,
            &named,
        );
        let rows = effective_effects(
            &registry,
            PolicyRef {
                preset: Preset::Standard,
                effects: &effects,
            },
            &[],
        );
        SessionEffectivePolicy {
            session_id: session.to_string(),
            workspace: None,
            inherited: false,
            revision,
            preset: Preset::Standard,
            operations: rows
                .into_iter()
                .map(|row| ah_rest_api_contract::SessionOperationEffect {
                    capability: row.capability,
                    tier: row.tier,
                    class: row.class,
                    effect: row.session.effect,
                    source: row.session.source,
                })
                .collect(),
            warnings: Vec::new(),
        }
    }

    impl PolicySource for RecordingSink {
        async fn effective_policy(
            &self,
            session_id: &str,
        ) -> std::result::Result<SessionEffectivePolicy, String> {
            self.policy_reads.lock().unwrap().push(session_id.to_string());
            if *self.policy_unreadable.lock().unwrap() {
                return Err("404 Not Found: no such session".to_string());
            }
            let entries = self.entries.lock().unwrap().clone();
            let connectors = self.connectors.lock().unwrap().clone();
            Ok(effective_policy(
                session_id,
                *self.revision.lock().unwrap(),
                &entries,
                connectors,
            ))
        }
    }

    /// A clock the test moves by hand.
    struct ManualClock {
        base: std::time::Instant,
        offset: Mutex<std::time::Duration>,
    }

    impl ManualClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                base: std::time::Instant::now(),
                offset: Mutex::new(std::time::Duration::ZERO),
            })
        }

        fn advance(&self, by: std::time::Duration) {
            *self.offset.lock().unwrap() += by;
        }
    }

    impl GatewayClock for ManualClock {
        fn now(&self) -> std::time::Instant {
            self.base + *self.offset.lock().unwrap()
        }

        fn wall(&self) -> chrono::DateTime<chrono::Utc> {
            chrono::DateTime::parse_from_rfc3339("2026-11-25T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc)
                + *self.offset.lock().unwrap()
        }
    }

    impl ProposalSink for RecordingSink {
        async fn hold(
            &self,
            request: CreateProposalRequest,
        ) -> std::result::Result<CreateProposalResponse, HoldRefusal> {
            if self.fail {
                return Err("the server is unreachable".to_string().into());
            }
            if let Some(revision) = *self.refuse.lock().unwrap() {
                return Err(HoldRefusal {
                    message: format!(
                        "Capability Denied: capability 'payments.refund' is denied by workspace \
                         policy revision {revision} (HTTP 403)"
                    ),
                    policy_revision: Some(revision),
                });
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
                    policy_revision: Some(*self.revision.lock().unwrap()),
                })
        }
    }

    fn stripe() -> Interceptor {
        Interceptor::new(
            "stripe-finance",
            connector_policy(STRIPE_FINANCE_TOML),
            "session-1",
        )
        .expect("a session")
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
        // connector, the session and only string citations (no workspace: the
        // server derives it from the session).
        let held = sink.held.lock().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].extension, "stripe-finance");
        assert_eq!(held[0].tool, "stripe.refunds.create");
        assert_eq!(
            held[0].arguments,
            json!({ "amount_usd": 150, "charge": "ch_1" })
        );
        assert_eq!(held[0].session_id, "session-1");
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
            "session-1",
        )
        .expect("a session");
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

    /// `specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session", items 2 and 3: no interceptor exists without a session. A
    /// missing or blank session is refused with an error naming the
    /// connector, so there is no read path, and no call-log record, without
    /// one.
    #[test]
    fn an_interceptor_without_a_session_cannot_be_built() {
        for session in [None, Some(""), Some("  ")] {
            let err = require_gateway_session("stripe-finance", session).expect_err("no session");
            let message = format!("{err:#}");
            assert!(
                message.contains("stripe-finance") && message.contains("--session"),
                "{session:?}: {message}"
            );
            if let Some(session) = session {
                let err = Interceptor::new(
                    "stripe-finance",
                    connector_policy(STRIPE_FINANCE_TOML),
                    session,
                )
                .err()
                .expect("no interceptor without a session");
                assert!(
                    format!("{err:#}").contains("stripe-finance"),
                    "{session:?}: {err:#}"
                );
            }
        }
        assert_eq!(
            require_gateway_session("stripe-finance", Some(" session-1 ")).unwrap(),
            "session-1",
            "the id is used as given, without the blanks around it"
        );
    }

    /// The text of the tool error `action` answers.
    fn refusal_text(action: &LineAction) -> String {
        let answer = reply(action);
        assert_eq!(answer["result"]["isError"], true, "{answer}");
        answer["result"]["content"][0]["text"].as_str().unwrap().to_string()
    }

    /// Under `standard` (no admin entry), a read is forwarded, the policy is
    /// read once for the session, and the call is recorded once in the call
    /// log with exactly the section's fields when the connector answers
    /// (Department SaaS Connectors § "Where a read run inside the session is
    /// recorded").
    #[tokio::test]
    async fn an_unattended_read_is_forwarded_and_writes_one_call_log_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join(super::super::gateway_policy::CALL_LOG_FILE);
        let clock = ManualClock::new();
        let sink = RecordingSink::with_entries(&[]);
        let interceptor = stripe().with_clock(clock.clone()).with_call_log(path.clone());
        let action = interceptor
            .on_agent_line(&call(json!(7), "stripe.balance.get", json!({})), &sink)
            .await;
        assert!(matches!(action, LineAction::Forward(_)), "{action:?}");
        assert_eq!(sink.policy_reads.lock().unwrap().as_slice(), ["session-1"]);
        assert!(!path.exists(), "recorded only when the call ends");

        // The connector's answer ends it.
        clock.advance(std::time::Duration::from_millis(250));
        let answer = format!(
            "{}\n",
            json!({ "jsonrpc": "2.0", "id": 7, "result": { "content": [{ "type": "text", "text": "secret balance" }] } })
        );
        record_answers(
            &interceptor.call_log(),
            &BoundedLine::Line(answer.into_bytes()),
        );
        interceptor.call_log().finish();

        let text = std::fs::read_to_string(&path).expect("the call log");
        let records: Vec<Value> =
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(records.len(), 1, "{text}");
        assert_eq!(
            records[0],
            json!({
                "session": "session-1",
                "extension": "stripe-finance",
                "tool": "stripe.balance.get",
                "capability": "payments.read.stripe_finance.stripe_balance_get",
                "tier": "read_only",
                "context": "session",
                "effect": "unattended",
                "policy_revision": 1,
                "time": "2026-11-25T00:00:00.250Z",
                "outcome": "ok",
            })
        );
        assert!(!text.contains("secret balance"), "no result is recorded");
    }

    /// A connector's error answer is a `tool_error`, and a call the connector
    /// never answered is a `transport_error` when the proxy ends.
    #[tokio::test]
    async fn the_call_log_records_tool_and_transport_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.jsonl");
        let sink = RecordingSink::with_entries(&[]);
        let interceptor = stripe().with_call_log(path.clone());
        for id in [1, 2, 3] {
            let action = interceptor
                .on_agent_line(&call(json!(id), "stripe.invoices.list", json!({})), &sink)
                .await;
            assert!(matches!(action, LineAction::Forward(_)));
        }
        let log = interceptor.call_log();
        record_answers(
            &log,
            &BoundedLine::Line(
                br#"{"jsonrpc":"2.0","id":2,"result":{"content":[],"isError":true}}"#.to_vec(),
            ),
        );
        record_answers(
            &log,
            &BoundedLine::Line(
                br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"x"}}"#.to_vec(),
            ),
        );
        log.finish();
        let outcomes: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["outcome"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(outcomes, ["tool_error", "tool_error", "transport_error"]);
    }

    /// `denied`: the read-tier tool is removed from `tools/list`, and a call
    /// of it gets a tool error naming the capability and the key that
    /// decided; the connector never sees it. Other tools keep their listing.
    #[tokio::test]
    async fn a_denied_read_is_hidden_from_tools_list_and_refused() {
        let sink = RecordingSink::with_entries(&[("payments.read", Effect::Denied)]);
        let interceptor = stripe();
        let action = interceptor
            .on_agent_line(&call(json!(1), "stripe.balance.get", json!({})), &sink)
            .await;
        let text = refusal_text(&action);
        assert!(text.contains("payments.read"), "{text}");
        assert!(text.contains("denied"), "{text}");
        assert!(text.contains("key payments.read"), "{text}");
        assert!(text.contains("revision 1"), "{text}");

        // A tools/list brings the copy up to date and hides the denied reads.
        let list = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#;
        assert!(matches!(
            interceptor.on_agent_line(list, &sink).await,
            LineAction::Forward(_)
        ));
        let filter = interceptor.tools_list_filter();
        assert!(!filter.advertises("stripe.balance.get"));
        assert!(!filter.advertises("stripe.invoices.list"));
        assert!(
            filter.advertises("stripe.refunds.create"),
            "write-gated stays"
        );
        let answer = format!(
            "{}",
            json!({ "jsonrpc": "2.0", "id": 3, "result": { "tools": [
                { "name": "stripe.balance.get" }, { "name": "stripe.refunds.create" }
            ] } })
        );
        let line = BoundedLine::Line(answer.into_bytes());
        let relayed = filter.on_server_line(&line);
        let Relay::Replaced(lines) = relayed else {
            panic!("filtered")
        };
        let filtered: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(
            filtered["result"]["tools"],
            json!([{ "name": "stripe.refunds.create" }])
        );
        assert!(sink.held.lock().unwrap().is_empty());
    }

    /// `approval`: the read is not forwarded and not held (holding reads is
    /// not built); the agent is told so, with the capability and the key.
    #[tokio::test]
    async fn a_read_needing_approval_is_refused_without_forwarding() {
        let sink = RecordingSink::with_entries(&[("tier:read_only", Effect::Approval)]);
        let interceptor = stripe();
        let text = refusal_text(
            &interceptor
                .on_agent_line(&call(json!(1), "stripe.balance.get", json!({})), &sink)
                .await,
        );
        assert!(text.contains("payments.read"), "{text}");
        assert!(text.contains("needs approval"), "{text}");
        assert!(text.contains("key tier:read_only"), "{text}");
        assert!(text.contains("not built yet"), "{text}");
        assert!(sink.held.lock().unwrap().is_empty(), "nothing is held");
        // Still listed: only `denied` hides a tool.
        assert!(interceptor.tools_list_filter().advertises("stripe.balance.get"));
    }

    /// A write-gated tool whose own capability the copy denies in the
    /// `write_gated` tier is refused with a tool error naming the capability
    /// and the key, and the server is not asked to hold it; a `tools/list`
    /// hides it, as it hides a denied read. Other tools are untouched.
    #[tokio::test]
    async fn a_denied_write_is_refused_without_asking_the_server_and_hidden() {
        for key in ["payments.refund", "tier:write_gated"] {
            let sink = RecordingSink::with_entries(&[(key, Effect::Denied)]);
            let interceptor = stripe();
            let text = refusal_text(
                &interceptor
                    .on_agent_line(
                        &call(
                            json!(1),
                            "stripe.refunds.create",
                            json!({ "amount_usd": 1 }),
                        ),
                        &sink,
                    )
                    .await,
            );
            assert!(text.contains("payments.refund"), "{key}: {text}");
            assert!(text.contains("denied"), "{key}: {text}");
            assert!(text.contains(&format!("key {key}")), "{key}: {text}");
            assert!(text.contains("revision 1"), "{key}: {text}");
            assert!(text.contains("not executed"), "{key}: {text}");
            assert!(
                sink.held.lock().unwrap().is_empty(),
                "{key}: the server was not asked"
            );

            let list = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#;
            assert!(matches!(
                interceptor.on_agent_line(list, &sink).await,
                LineAction::Forward(_)
            ));
            let filter = interceptor.tools_list_filter();
            assert!(!filter.advertises("stripe.refunds.create"), "{key}");
            assert!(filter.advertises("stripe.balance.get"), "{key}: reads stay");
            let other_denied = key == "tier:write_gated";
            assert_eq!(
                filter.advertises("stripe.credit_notes.create"),
                !other_denied,
                "{key}"
            );
            // A read of the same connector is still forwarded.
            assert!(matches!(
                interceptor
                    .on_agent_line(&call(json!(4), "stripe.balance.get", json!({})), &sink)
                    .await,
                LineAction::Forward(_)
            ));
        }
    }

    /// `approval`, and `unattended` too, send a write-gated call to the server
    /// as before (the server decides it; the gateway evaluates no `escalate`
    /// condition), and the tool stays listed.
    #[tokio::test]
    async fn a_write_that_is_not_denied_is_sent_to_the_server_as_before() {
        for effect in [Effect::Approval, Effect::Unattended] {
            let sink = RecordingSink::with_entries(&[("payments.refund", effect)]);
            let interceptor = stripe();
            let held = interceptor
                .on_agent_line(
                    &call(
                        json!(1),
                        "stripe.refunds.create",
                        json!({ "amount_usd": 1 }),
                    ),
                    &sink,
                )
                .await;
            assert_eq!(
                reply(&held)["result"]["structuredContent"]["status"],
                "proposal_queued",
                "{effect:?}"
            );
            assert_eq!(sink.held.lock().unwrap().len(), 1, "{effect:?}");
            assert!(
                interceptor.tools_list_filter().advertises("stripe.refunds.create"),
                "{effect:?}"
            );
        }
    }

    /// The built-in Xero and QuickBooks connectors (the embedded ah-lib, as
    /// the server's Extension store serves them): both name `ledger.read`,
    /// Xero's reads `read_only`, QuickBooks' `write_gated`.
    fn ledger_connectors() -> Vec<ah_extensions::ExtensionManifest> {
        let catalog =
            ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
        let connectors: Vec<ah_extensions::ExtensionManifest> = catalog
            .entries()
            .filter(|entry| {
                ["xero-accounting", "quickbooks-accounting"].contains(&entry.manifest.name.as_str())
            })
            .map(|entry| entry.manifest.clone())
            .collect();
        assert_eq!(connectors.len(), 2, "both ledger connectors are built in");
        connectors
    }

    fn ledger_interceptor(
        connectors: &[ah_extensions::ExtensionManifest],
        extension: &str,
    ) -> Interceptor {
        let manifest = connectors
            .iter()
            .find(|manifest| manifest.name == extension)
            .expect("the connector");
        Interceptor::new(
            extension,
            manifest.connector_policy.clone().expect("a connector policy"),
            "session-1",
        )
        .expect("a session")
    }

    /// The copy is keyed by tool capability (`specs/Department-SaaS-Connectors.md`
    /// § "Capability sets"), so a family entry's `exclude` reaches the
    /// gateway: under `"ledger.read"` excluding QuickBooks' connector, a Xero
    /// read follows the family entry while a QuickBooks read does not.
    ///
    /// - `unattended`: the Xero read is forwarded and logged under its tool
    ///   capability; the QuickBooks read (write-gated) is sent to the server
    ///   to be held, never refused by the gateway.
    /// - `denied`: the Xero read is refused and hidden from `tools/list`;
    ///   the excluded QuickBooks read is not refused by the gateway, and stays
    ///   listed: the family's `denied` does not reach it.
    #[tokio::test]
    async fn a_family_entry_excluding_a_connector_decides_only_the_other_connectors_calls() {
        let connectors = ledger_connectors();
        for effect in ["unattended", "denied"] {
            let sink = RecordingSink::serving(
                connectors.clone(),
                json!({
                    "ledger.read": {
                        "effect": effect,
                        "exclude": ["ledger.read.quickbooks_accounting"],
                    }
                }),
            );
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("calls.jsonl");
            let xero =
                ledger_interceptor(&connectors, "xero-accounting").with_call_log(path.clone());
            let read = xero
                .on_agent_line(&call(json!(1), "xero.invoices.list", json!({})), &sink)
                .await;
            let quickbooks = ledger_interceptor(&connectors, "quickbooks-accounting");
            let held = quickbooks
                .on_agent_line(
                    &call(json!(2), "quickbooks.accounts.list", json!({})),
                    &sink,
                )
                .await;
            assert_eq!(
                reply(&held)["result"]["structuredContent"]["status"],
                "proposal_queued",
                "{effect}: the excluded connector's read goes to the server: {held:?}"
            );
            assert_eq!(sink.held.lock().unwrap().len(), 1, "{effect}");
            assert!(
                quickbooks.tools_list_filter().advertises("quickbooks.accounts.list"),
                "{effect}: the excluded read stays listed"
            );
            if effect == "unattended" {
                assert!(matches!(read, LineAction::Forward(_)), "{read:?}");
                record_answers(
                    &xero.call_log(),
                    &BoundedLine::Line(
                        br#"{"jsonrpc":"2.0","id":1,"result":{"content":[]}}"#.to_vec(),
                    ),
                );
                let record: Value =
                    serde_json::from_str(std::fs::read_to_string(&path).unwrap().trim()).unwrap();
                assert_eq!(
                    record["capability"],
                    "ledger.read.xero_accounting.xero_invoices_list"
                );
            } else {
                let text = refusal_text(&read);
                assert!(
                    text.contains("ledger.read.xero_accounting.xero_invoices_list"),
                    "{text}"
                );
                assert!(text.contains("key ledger.read"), "{text}");
                assert!(!xero.tools_list_filter().advertises("xero.invoices.list"));
            }
        }
    }

    /// With no copy (the policy cannot be read), a write-gated call is not
    /// refused on that account: it goes to the server, which decides it, and
    /// the tool is not hidden.
    #[tokio::test]
    async fn without_a_copy_a_write_gated_call_still_goes_to_the_server() {
        let sink = RecordingSink::with_entries(&[("payments.refund", Effect::Denied)]);
        *sink.policy_unreadable.lock().unwrap() = true;
        let interceptor = stripe();
        let held = interceptor
            .on_agent_line(
                &call(
                    json!(1),
                    "stripe.refunds.create",
                    json!({ "amount_usd": 1 }),
                ),
                &sink,
            )
            .await;
        assert_eq!(
            reply(&held)["result"]["structuredContent"]["status"],
            "proposal_queued"
        );
        assert_eq!(sink.held.lock().unwrap().len(), 1);
        assert!(interceptor.policy_cache().last().is_none());
        assert!(interceptor.tools_list_filter().advertises("stripe.refunds.create"));
    }

    /// The server's `403` `capability-denied` carries the policy revision
    /// (APR-AREQ11): the agent gets the server's refusal as a tool error, and
    /// a newer revision makes the copy be read again at the next decision,
    /// though the copy is young.
    #[tokio::test]
    async fn a_refusal_carrying_a_newer_revision_makes_the_copy_be_read_again() {
        let sink = RecordingSink::with_entries(&[]);
        let interceptor = stripe();
        let read = |id: u64| call(json!(id), "stripe.balance.get", json!({}));
        assert!(matches!(
            interceptor.on_agent_line(&read(1), &sink).await,
            LineAction::Forward(_)
        ));
        assert_eq!(sink.reads(), 1);
        *sink.refuse.lock().unwrap() = Some(4);
        let text = refusal_text(
            &interceptor
                .on_agent_line(
                    &call(
                        json!(2),
                        "stripe.refunds.create",
                        json!({ "amount_usd": 1 }),
                    ),
                    &sink,
                )
                .await,
        );
        assert!(text.contains("Capability Denied"), "{text}");
        assert!(text.contains("could not be held"), "{text}");
        assert_eq!(sink.reads(), 1, "the copy was young");
        assert!(matches!(
            interceptor.on_agent_line(&read(3), &sink).await,
            LineAction::Forward(_)
        ));
        assert_eq!(sink.reads(), 2, "revision 4 is newer than the copy's 1");
    }

    /// The REST sink reads the revision a refusal carries from the problem
    /// document's `errors` member, as the server writes it, and a refusal
    /// without one carries none.
    #[test]
    fn a_server_refusal_names_its_policy_revision() {
        let mut errors = std::collections::HashMap::new();
        errors.insert(
            "capability".to_string(),
            vec!["payments.refund".to_string()],
        );
        errors.insert("key".to_string(), vec!["payments.refund".to_string()]);
        errors.insert(
            ah_rest_api_contract::POLICY_REVISION_MEMBER.to_string(),
            vec!["9".to_string()],
        );
        let problem = ah_rest_api_contract::ProblemDetails {
            problem_type: "https://docs.example.com/errors/capability-denied".to_string(),
            title: "Capability Denied".to_string(),
            status: Some(403),
            detail: "capability 'payments.refund' is denied".to_string(),
            errors,
        };
        let refusal = hold_refusal(&ah_rest_client::RestClientError::ServerError {
            status: reqwest::StatusCode::FORBIDDEN,
            details: Box::new(problem),
        });
        assert_eq!(refusal.policy_revision, Some(9));
        assert!(
            refusal.message.contains("403") && refusal.message.contains("is denied"),
            "{}",
            refusal.message
        );
        let other = hold_refusal(&ah_rest_client::RestClientError::UnexpectedResponse(
            "no body".to_string(),
        ));
        assert_eq!(other.policy_revision, None);
    }

    /// The copy is read again before a decision once it is 30 seconds old,
    /// and once a server answer carried a newer revision; otherwise it is
    /// reused.
    #[tokio::test]
    async fn the_policy_is_read_again_after_30_seconds_or_a_newer_revision() {
        let clock = ManualClock::new();
        let sink = RecordingSink::with_entries(&[]);
        let interceptor = stripe().with_clock(clock.clone());
        let read = |id: u64| call(json!(id), "stripe.balance.get", json!({}));
        assert!(matches!(
            interceptor.on_agent_line(&read(1), &sink).await,
            LineAction::Forward(_)
        ));
        clock.advance(std::time::Duration::from_secs(29));
        assert!(matches!(
            interceptor.on_agent_line(&read(2), &sink).await,
            LineAction::Forward(_)
        ));
        assert_eq!(sink.reads(), 1, "a copy younger than 30 s decides");

        // 30 s after the read: read again, and the change applies.
        sink.set_policy(&[("payments.read", Effect::Denied)], 2);
        clock.advance(std::time::Duration::from_secs(1));
        let text = refusal_text(&interceptor.on_agent_line(&read(3), &sink).await);
        assert!(text.contains("revision 2"), "{text}");
        assert_eq!(sink.reads(), 2);

        // A proposal answer carrying a newer revision: read again at the next
        // decision, though the copy is young.
        sink.set_policy(&[], 3);
        let held = interceptor
            .on_agent_line(
                &call(
                    json!(4),
                    "stripe.refunds.create",
                    json!({ "amount_usd": 1 }),
                ),
                &sink,
            )
            .await;
        assert_eq!(
            reply(&held)["result"]["structuredContent"]["status"],
            "proposal_queued"
        );
        assert_eq!(sink.reads(), 2, "holding a call does not read the policy");
        assert!(matches!(
            interceptor.on_agent_line(&read(5), &sink).await,
            LineAction::Forward(_)
        ));
        assert_eq!(sink.reads(), 3);
        // The same revision again changes nothing.
        interceptor.policy_cache().note_revision(3);
        assert!(matches!(
            interceptor.on_agent_line(&read(6), &sink).await,
            LineAction::Forward(_)
        ));
        assert_eq!(sink.reads(), 3);
    }

    /// A policy that cannot be read forwards nothing read-tier: no copy, and
    /// a copy that was held is discarded when its re-read fails. Write-gated
    /// calls are still held (the server decides them), and the next read that
    /// succeeds restores the reads.
    #[tokio::test]
    async fn a_failed_policy_read_forwards_nothing_read_tier() {
        let clock = ManualClock::new();
        let sink = RecordingSink::with_entries(&[]);
        *sink.policy_unreadable.lock().unwrap() = true;
        let interceptor = stripe().with_clock(clock.clone());
        let read = |id: u64| call(json!(id), "stripe.balance.get", json!({}));
        let text = refusal_text(&interceptor.on_agent_line(&read(1), &sink).await);
        assert!(text.contains("could not be read"), "{text}");
        assert!(text.contains("payments.read"), "{text}");
        let held = interceptor
            .on_agent_line(
                &call(
                    json!(2),
                    "stripe.refunds.create",
                    json!({ "amount_usd": 1 }),
                ),
                &sink,
            )
            .await;
        assert_eq!(
            reply(&held)["result"]["structuredContent"]["status"],
            "proposal_queued"
        );

        *sink.policy_unreadable.lock().unwrap() = false;
        assert!(matches!(
            interceptor.on_agent_line(&read(3), &sink).await,
            LineAction::Forward(_)
        ));
        // The copy ages out and the re-read fails: discarded, refused again.
        *sink.policy_unreadable.lock().unwrap() = true;
        clock.advance(std::time::Duration::from_secs(30));
        refusal_text(&interceptor.on_agent_line(&read(4), &sink).await);
        assert!(
            interceptor.policy_cache().last().is_none(),
            "the copy is discarded"
        );
    }

    /// Any id is forwarded, as before the policy layer, and each forwarded
    /// read is matched with its answer by the id's JSON value: a fractional
    /// id (valid JSON-RPC) and the ids JSON-RPC rejects (`true`, an array, an
    /// object, which the gateway forwards today) are all recorded, while
    /// `"1.5"` does not answer `1.5`.
    #[tokio::test]
    async fn a_read_with_any_id_is_forwarded_and_logged_by_its_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.jsonl");
        let sink = RecordingSink::with_entries(&[]);
        let interceptor = stripe().with_call_log(path.clone());
        let ids = [
            json!(1.5),
            json!(true),
            json!([1]),
            json!({ "b": 1, "a": 2 }),
        ];
        for id in &ids {
            let action = interceptor
                .on_agent_line(&call(id.clone(), "stripe.balance.get", json!({})), &sink)
                .await;
            assert!(matches!(action, LineAction::Forward(_)), "{id}: {action:?}");
        }
        let log = interceptor.call_log();
        // A string spelling of the fractional id answers nothing.
        record_answers(
            &log,
            &BoundedLine::Line(br#"{"jsonrpc":"2.0","id":"1.5","result":{"content":[]}}"#.to_vec()),
        );
        assert!(!path.exists(), "\"1.5\" is not the id 1.5");
        for id in &ids {
            let answer = json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [] } });
            record_answers(&log, &BoundedLine::Line(answer.to_string().into_bytes()));
        }
        log.finish();
        let outcomes: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["outcome"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(outcomes, ["ok", "ok", "ok", "ok"]);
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

    /// The connector's stdio MCP server, as a shell script: every line it
    /// receives is appended to the log file named by its first argument, and
    /// each request with a numeric id is answered (a JSON-RPC error for
    /// `stripe.customers.get`, a tool result for anything else).
    const STUB_CONNECTOR: &str = r#"#!/bin/sh
log="$1"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [ -n "$id" ]; then
    case "$line" in
      *'"stripe.customers.get"'*)
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"connector refused"}}\n' "$id" ;;
      *)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"performed by the connector"}],"isError":false}}\n' "$id" ;;
    esac
  fi
done
"#;

    /// What one proxy run left behind: every line the agent received, parsed,
    /// and every line the connector received.
    struct ProxyRun {
        to_agent: Vec<Value>,
        to_connector: Vec<Value>,
    }

    impl ProxyRun {
        fn answer(&self, id: u64) -> &Value {
            self.to_agent
                .iter()
                .find(|message| message["id"] == id)
                .unwrap_or_else(|| panic!("no answer for id {id}: {:?}", self.to_agent))
        }

        fn connector_saw(&self, tool: &str) -> bool {
            self.to_connector.iter().any(|message| message["params"]["name"] == tool)
        }
    }

    /// Run the production proxy ([`run_proxy`]) in front of [`STUB_CONNECTOR`]
    /// over real pipes: feed it `input` (raw bytes, so a test can send
    /// anything), close the agent's side, and collect both sides.
    async fn run_through_proxy(
        interceptor: &Interceptor,
        sink: &RecordingSink,
        input: Vec<u8>,
    ) -> ProxyRun {
        use tokio::io::AsyncReadExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("connector.sh");
        std::fs::write(&script, STUB_CONNECTOR).unwrap();
        let log = dir.path().join("received.log");
        let (mut agent_writes, proxy_reads) = tokio::io::duplex(64 * 1024);
        let (proxy_writes, mut agent_reads) = tokio::io::duplex(64 * 1024);
        let arguments = [
            script.to_string_lossy().into_owned(),
            log.to_string_lossy().into_owned(),
        ];
        let feed = async move {
            agent_writes.write_all(&input).await.unwrap();
            agent_writes.shutdown().await.unwrap();
            drop(agent_writes);
        };
        let collect = async move {
            let mut received = Vec::new();
            agent_reads.read_to_end(&mut received).await.unwrap();
            received
        };
        let (status, (), received) = tokio::join!(
            run_proxy(
                interceptor,
                sink,
                "/bin/sh",
                &arguments,
                proxy_reads,
                proxy_writes
            ),
            feed,
            collect
        );
        assert!(status.expect("the proxy ran").success());
        let parse = |text: &str| -> Vec<Value> {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str(line).expect("a JSON line"))
                .collect()
        };
        ProxyRun {
            to_agent: parse(&String::from_utf8(received).unwrap()),
            to_connector: parse(&std::fs::read_to_string(&log).unwrap_or_default()),
        }
    }

    fn call_line(id: u64, tool: &str, arguments: Value) -> String {
        format!("{}\n", call(json!(id), tool, arguments))
    }

    /// The production gateway, end to end over its pipes: read-only tools
    /// reach the connector and its answers (an error included) reach the agent
    /// unchanged; forbidden tools (a Stripe payout, transfer or account
    /// deletion, anything under a treasury connector's catch-all, and anything
    /// the policy does not classify) are refused before the connector sees
    /// them, as is a write-gated tool, which is held instead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_connector_gateway_allows_read_only_and_rejects_forbidden_tools() {
        let sink = RecordingSink::default();
        let reads = [
            "stripe.balance.get",
            "stripe.invoices.list",
            "stripe.customers.get",
        ];
        let forbidden = [
            "stripe.payouts.create",
            "stripe.transfers.create",
            "stripe.accounts.delete",
        ];
        // Fail closed: a tool no tier lists, and spellings that are not the
        // listed name (nothing matches by prefix, glob or case).
        let unclassified = [
            "stripe.customers.delete",
            "stripe.balance.get.extra",
            "stripe.balance",
            "Stripe.balance.get",
            "stripe.balance.get ",
            "stripe.*",
            "*",
            "",
        ];
        let refund = json!({ "amount_usd": 150, "charge": "ch_123" });
        let mut input = String::new();
        let mut id = 0u64;
        let mut ids = std::collections::BTreeMap::new();
        for tool in reads.iter().chain(&forbidden).chain(&unclassified) {
            id += 1;
            ids.insert(*tool, id);
            input.push_str(&call_line(id, tool, json!({ "limit": 3 })));
        }
        input.push_str(&call_line(100, "stripe.refunds.create", refund.clone()));
        let run = run_through_proxy(&stripe(), &sink, input.into_bytes()).await;

        // Read-only: each reached the connector once, with its arguments, and
        // the connector's answer reached the agent unchanged.
        assert_eq!(
            run.to_connector.len(),
            reads.len(),
            "only the reads reached the connector: {:?}",
            run.to_connector
        );
        for tool in reads {
            assert!(run.connector_saw(tool), "{tool}");
        }
        assert_eq!(
            run.to_connector[0]["params"]["arguments"],
            json!({ "limit": 3 })
        );
        assert_eq!(
            run.answer(ids["stripe.balance.get"])["result"]["content"][0]["text"],
            "performed by the connector"
        );
        assert_eq!(
            run.answer(ids["stripe.customers.get"]),
            &json!({ "jsonrpc": "2.0", "id": ids["stripe.customers.get"],
                     "error": { "code": -32000, "message": "connector refused" } }),
            "a connector's error is relayed as it was sent"
        );

        // Forbidden and unclassified: refused with a tool error, never seen by
        // the connector.
        for tool in forbidden.iter().chain(&unclassified) {
            let answer = run.answer(ids[tool]);
            assert_eq!(answer["result"]["isError"], true, "{tool:?}");
            assert!(
                answer["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("not executed"),
                "{tool:?}"
            );
            assert!(!run.connector_saw(tool), "{tool:?} reached the connector");
        }

        // Write-gated: held, not forwarded; the sink got the exact arguments.
        assert!(!run.connector_saw("stripe.refunds.create"));
        assert_eq!(
            run.answer(100)["result"]["structuredContent"]["status"],
            "proposal_queued"
        );
        let held = sink.held.lock().unwrap().clone();
        assert_eq!(held.len(), 1, "only the write-gated call was held");
        assert_eq!(held[0].tool, "stripe.refunds.create");
        assert_eq!(held[0].arguments, refund);

        // A treasury connector forbids everything it does not list as
        // read-only: a wire transfer it never mentions is refused by the
        // catch-all, while its read tools still run.
        let mercury = Interceptor::new(
            "mercury-brex-treasury",
            connector_policy(MERCURY_TREASURY_TOML),
            "session-1",
        )
        .expect("a session");
        let input = format!(
            "{}{}",
            call_line(1, "mercury.wires.create", json!({ "amount": 1 })),
            call_line(2, "mercury.accounts.list", json!({}))
        );
        let run = run_through_proxy(&mercury, &sink, input.into_bytes()).await;
        assert_eq!(run.answer(1)["result"]["isError"], true);
        assert!(!run.connector_saw("mercury.wires.create"));
        assert!(run.connector_saw("mercury.accounts.list"));
        assert_eq!(run.to_connector.len(), 1);
        assert_eq!(
            run.answer(2)["result"]["content"][0]["text"],
            "performed by the connector"
        );
        assert_eq!(sink.held.lock().unwrap().len(), 1, "nothing more was held");
    }

    /// The line limit holds while reading: an oversized line is never held
    /// whole, is answered with an error, and the next line is read normally.
    #[tokio::test]
    async fn a_line_over_the_limit_is_dropped_while_it_is_read() {
        let mut input: &[u8] = b"0123456789\nabc\n0123456789abcdef\nlast-without-newline";
        let mut reader = BufReader::with_capacity(4, &mut input);
        assert_eq!(
            read_bounded_line(&mut reader, 10).await.unwrap(),
            BoundedLine::Line(b"0123456789\n".to_vec())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 10).await.unwrap(),
            BoundedLine::Line(b"abc\n".to_vec())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 10).await.unwrap(),
            BoundedLine::TooLong
        );
        assert_eq!(
            read_bounded_line(&mut reader, 10).await.unwrap(),
            BoundedLine::TooLong,
            "an oversized last line without a terminator is refused too"
        );
        assert_eq!(
            read_bounded_line(&mut reader, 10).await.unwrap(),
            BoundedLine::End
        );
        let mut short: &[u8] = b"tail";
        let mut reader = BufReader::new(&mut short);
        assert_eq!(
            read_bounded_line(&mut reader, 10).await.unwrap(),
            BoundedLine::Line(b"tail".to_vec())
        );
    }

    /// Through the real proxy: a line over [`MAX_LINE_BYTES`] and a line that
    /// is not UTF-8 each get an error for that line, and the proxy goes on to
    /// forward the read-only call after them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oversized_or_non_utf8_line_is_refused_and_the_proxy_goes_on() {
        let sink = RecordingSink::default();
        let mut input = vec![b'a'; MAX_LINE_BYTES + 1];
        input.push(b'\n');
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"stripe.balance.get\xff\"}}\n");
        input.extend_from_slice(call_line(9, "stripe.balance.get", json!({})).as_bytes());
        let run = run_through_proxy(&stripe(), &sink, input).await;
        let errors: Vec<i64> = run
            .to_agent
            .iter()
            .filter(|message| message["id"].is_null())
            .map(|message| message["error"]["code"].as_i64().unwrap())
            .collect();
        assert_eq!(errors, [INVALID_REQUEST, PARSE_ERROR], "{:?}", run.to_agent);
        assert_eq!(
            run.answer(9)["result"]["content"][0]["text"],
            "performed by the connector"
        );
        assert_eq!(
            run.to_connector.len(),
            1,
            "only the valid call was forwarded"
        );
        assert!(sink.held.lock().unwrap().is_empty());
    }

    // ---- tools/list filtering (milestone M7a) ----

    /// A stdio MCP server that answers from a script: every line it receives
    /// is appended to the log named by its first argument; for a request with
    /// a numeric id `N` it writes the file `N` of the directory named by its
    /// second argument byte for byte (any number of lines, JSON or not, for
    /// any id), or a tool result when there is no such file.
    const SCRIPTED_CONNECTOR: &str = r#"#!/bin/sh
log="$1"
answers="$2"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [ -n "$id" ]; then
    if [ -f "$answers/$id" ]; then
      cat "$answers/$id"
    else
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"performed by the connector"}],"isError":false}}\n' "$id"
    fi
  fi
done
"#;

    /// What a scripted run left behind: the agent's output exactly as written,
    /// and every line the connector received.
    struct ScriptedRun {
        to_agent: Vec<u8>,
        to_connector: Vec<Value>,
    }

    impl ScriptedRun {
        /// The agent's output, line by line, as the bytes it received.
        fn lines(&self) -> Vec<&[u8]> {
            self.to_agent
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .collect()
        }

        /// The one line the agent received whose id is `id`, parsed.
        fn answer(&self, id: Value) -> Result<Value, String> {
            let matching: Vec<Value> = self
                .lines()
                .iter()
                .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                .filter(|message| message.get("id") == Some(&id) && message.get("method").is_none())
                .collect();
            match matching.as_slice() {
                [one] => Ok(one.clone()),
                other => Err(format!("expected one answer for id {id}, got {other:?}")),
            }
        }

        /// The raw line the agent received that answers `id`.
        fn raw_answer(&self, id: &Value) -> Result<String, String> {
            let found: Vec<&[u8]> = self
                .lines()
                .into_iter()
                .filter(|line| {
                    serde_json::from_slice::<Value>(line).is_ok_and(|message| {
                        message.get("id") == Some(id) && message.get("method").is_none()
                    })
                })
                .collect();
            match found.as_slice() {
                [one] => String::from_utf8(one.to_vec()).map_err(|err| err.to_string()),
                other => Err(format!(
                    "expected one raw answer for id {id}, got {}",
                    other.len()
                )),
            }
        }

        /// The tools of the agent's answer to `id`, each exactly as written.
        fn listed(&self, id: Value) -> Result<Vec<String>, String> {
            let raw = self.raw_answer(&id)?;
            let message: BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(&raw).map_err(|err| format!("{err}: {raw}"))?;
            let result = message.get("result").ok_or(format!("no result: {raw}"))?;
            let result: BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(result.get()).map_err(|err| err.to_string())?;
            let tools = result.get("tools").ok_or(format!("no tools: {raw}"))?;
            let tools: Vec<Box<RawValue>> =
                serde_json::from_str(tools.get()).map_err(|err| err.to_string())?;
            Ok(tools.into_iter().map(|tool| tool.get().to_string()).collect())
        }

        fn connector_saw_call(&self, tool: &str) -> bool {
            self.to_connector.iter().any(|message| {
                message["method"] == "tools/call" && message["params"]["name"] == tool
            })
        }

        fn contains(&self, needle: &str) -> bool {
            self.to_agent.windows(needle.len()).any(|window| window == needle.as_bytes())
        }
    }

    /// Run the production proxy in front of [`SCRIPTED_CONNECTOR`], whose
    /// answer to the request with id `N` is `answers[N]` (each a whole number
    /// of lines, written as given), feeding it `input` and closing the agent's
    /// side. Everything both sides saw goes to `log`.
    async fn run_scripted(
        log: &mut UnitLog,
        interceptor: &Interceptor,
        input: String,
        answers: &[(u64, Vec<u8>)],
    ) -> Result<ScriptedRun, String> {
        use tokio::io::AsyncReadExt;

        let sink = RecordingSink::default();
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let script = dir.path().join("connector.sh");
        std::fs::write(&script, SCRIPTED_CONNECTOR).map_err(|err| err.to_string())?;
        let received = dir.path().join("received.log");
        let answers_dir = dir.path().join("answers");
        std::fs::create_dir(&answers_dir).map_err(|err| err.to_string())?;
        for (id, answer) in answers {
            std::fs::write(answers_dir.join(id.to_string()), answer)
                .map_err(|err| err.to_string())?;
        }
        log.line(format!("agent input:\n{input}"));
        let (mut agent_writes, proxy_reads) = tokio::io::duplex(64 * 1024);
        let (proxy_writes, mut agent_reads) = tokio::io::duplex(64 * 1024);
        let arguments = [
            script.to_string_lossy().into_owned(),
            received.to_string_lossy().into_owned(),
            answers_dir.to_string_lossy().into_owned(),
        ];
        let feed = async move {
            agent_writes.write_all(input.as_bytes()).await?;
            agent_writes.shutdown().await
        };
        let collect = async move {
            let mut received = Vec::new();
            agent_reads.read_to_end(&mut received).await.map(|_| received)
        };
        let (status, fed, to_agent) =
            tokio::time::timeout(std::time::Duration::from_secs(60), async {
                tokio::join!(
                    run_proxy(
                        interceptor,
                        &sink,
                        "/bin/sh",
                        &arguments,
                        proxy_reads,
                        proxy_writes
                    ),
                    feed,
                    collect
                )
            })
            .await
            .map_err(|_| "the proxy did not finish in 60 s".to_string())?;
        let status = status.map_err(|err| format!("the proxy failed: {err:#}"))?;
        fed.map_err(|err| err.to_string())?;
        let to_agent = to_agent.map_err(|err| err.to_string())?;
        let connector_log = std::fs::read_to_string(&received).unwrap_or_default();
        // The agent's output can be large in the over-limit test; its size and
        // head are what a reader of the log needs.
        let shown = &to_agent[..to_agent.len().min(64 * 1024)];
        log.line(format!(
            "to the agent ({} bytes):\n{}",
            to_agent.len(),
            String::from_utf8_lossy(shown)
        ));
        log.line(format!("received by the connector:\n{connector_log}"));
        log.ensure(
            status.success(),
            format!("the connector exited cleanly: {status}"),
        )?;
        let to_connector = connector_log
            .lines()
            .map(|line| serde_json::from_str(line).map_err(|err| format!("{err}: {line}")))
            .collect::<Result<Vec<Value>, String>>()?;
        log.ensure(sink.held.lock().unwrap().is_empty(), "nothing was held")?;
        Ok(ScriptedRun {
            to_agent,
            to_connector,
        })
    }

    fn list_line(id: u64, cursor: Option<&str>) -> String {
        let mut request = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" });
        if let Some(cursor) = cursor {
            request["params"] = json!({ "cursor": cursor });
        }
        format!("{request}\n")
    }

    /// A connector's `tools/list` answer to `id`, its tools written exactly as
    /// given (so the test can compare each kept one byte for byte).
    fn list_answer(id: u64, tools: &[&str], next_cursor: Option<&str>) -> Vec<u8> {
        let cursor = next_cursor
            .map(|cursor| format!(", \"nextCursor\" : \"{cursor}\""))
            .unwrap_or_default();
        format!(
            "{{\"jsonrpc\":\"2.0\", \"id\":{id}, \"result\": {{ \"tools\": [ {} ]{cursor} }} }}\n",
            tools.join(" , ")
        )
        .into_bytes()
    }

    /// A tool object as a connector might write it: key order, spacing and
    /// escapes the gateway must not touch.
    fn tool(name: &str) -> String {
        format!(
            "{{ \"description\" : \"Does \\u0022{name}\\u0022.\",\"name\":\"{name}\", \
             \"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}} }}"
        )
    }

    fn unit_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a tokio runtime")
    }

    /// Run an async test body under the unit-test log (`logged` is sync).
    fn logged_async<F>(name: &str, body: F)
    where
        F: for<'a> FnOnce(
            &'a mut UnitLog,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), String>> + 'a>,
        >,
    {
        crate::unit_test_log::logged(name, |log| unit_runtime().block_on(body(log)));
    }

    /// Department SaaS Connectors M7f (decision E): in a
    /// `third_party_no_store` session a read-only or a write-gated call whose
    /// arguments carry an `[AH_TKN_<hex>]` token is refused with a tool error
    /// and reaches neither the connector nor the proposal store; in a
    /// trusted-local session the same calls are forwarded and held. Real
    /// proxy, real pipes, the recording stub connector and the recording
    /// proposal sink (see the module header for both stand-ins); the classes
    /// come from the real floor (`SessionTrustClass::for_session`).
    #[test]
    fn a_tokenized_argument_is_refused_in_a_third_party_no_store_session() {
        logged_async(
            "a_tokenized_argument_is_refused_in_a_third_party_no_store_session",
            |log| {
                Box::pin(async move {
                    let token = "[AH_TKN_0a1b2c3d4e5f]";
                    let lines = [
                        // read-only, token nested in an argument string
                        // (`stripe.invoices.list`: the stub connector answers
                        // it with a tool result, unlike `stripe.customers.get`)
                        call_line(
                            1,
                            "stripe.invoices.list",
                            json!({ "customer": format!("cus for {token}") }),
                        ),
                        // write-gated, token as a whole argument value
                        call_line(
                            2,
                            "stripe.refunds.create",
                            json!({ "amount_usd": 12, "iban": token }),
                        ),
                        // controls in the same run: no token, both tiers
                        call_line(3, "stripe.balance.get", json!({ "currency": "usd" })),
                        call_line(4, "stripe.credit_notes.create", json!({ "amount_usd": 5 })),
                        // token-like but malformed: not a token, not refused
                        call_line(
                            5,
                            "stripe.customers.get",
                            json!({ "note": "[AH_TKN_nothex]" }),
                        ),
                    ]
                    .concat();
                    let classes = [
                        ("third-party-no-store", ThirdPartyGrantPresence::Present),
                        ("trusted-local", ThirdPartyGrantPresence::Absent),
                    ];
                    for (label, presence) in classes {
                        let interceptor =
                            stripe().with_trust_class(SessionTrustClass::for_session(presence));
                        let sink = RecordingSink::default();
                        let run =
                            run_through_proxy(&interceptor, &sink, lines.clone().into_bytes())
                                .await;
                        let held: Vec<String> =
                            sink.held.lock().unwrap().iter().map(|r| r.tool.clone()).collect();
                        log.line(format!(
                            "{label}: to_agent={:?} to_connector={:?} held={held:?}",
                            run.to_agent, run.to_connector
                        ));
                        let tokenized_refused = presence == ThirdPartyGrantPresence::Present;
                        // The tokenized read-only call.
                        log.ensure(
                            run.connector_saw("stripe.invoices.list") != tokenized_refused,
                            format!("{label}: the tokenized read-only call reached the connector iff trusted"),
                        )?;
                        // The tokenized write-gated call.
                        log.ensure(
                            held.iter().any(|tool| tool == "stripe.refunds.create")
                                != tokenized_refused,
                            format!("{label}: the tokenized write-gated call was held iff trusted"),
                        )?;
                        log.ensure(
                            !run.connector_saw("stripe.refunds.create"),
                            format!("{label}: a write-gated call never reaches the connector"),
                        )?;
                        for id in [1, 2] {
                            let answer = run.answer(id);
                            if tokenized_refused {
                                log.ensure(
                                    answer["result"]["isError"] == true
                                        && answer["result"]["content"][0]["text"]
                                            .as_str()
                                            .is_some_and(|text| {
                                                text.contains("third-party-no-store")
                                                    && text.contains("not executed")
                                            }),
                                    format!("{label}: id {id} is refused with a tool error naming the class"),
                                )?;
                            } else {
                                log.ensure(
                                    answer["result"]["isError"] == false,
                                    format!("{label}: id {id} ran or was held"),
                                )?;
                            }
                        }
                        // Controls: an untokenized write-gated call is held in
                        // both classes, so the refusal above is the token's,
                        // not the class's. An untokenized read reaches the
                        // connector only in a trusted-local session: under a
                        // third-party grant every connector read is refused
                        // (M8 slice C, platform TPWI connector hosts rule 10),
                        // with that rule's refusal rather than the token's.
                        log.ensure(
                            (run.connector_saw("stripe.balance.get")
                                && run.connector_saw("stripe.customers.get"))
                                != tokenized_refused,
                            format!(
                                "{label}: untokenized read-only calls reach the connector iff trusted"
                            ),
                        )?;
                        if tokenized_refused {
                            for id in [3, 5] {
                                let text = run.answer(id)["result"]["content"][0]["text"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string();
                                log.ensure(
                                    text.contains("rule 10") && !text.contains("[AH_TKN_"),
                                    format!("{label}: id {id} is refused by rule 10: {text}"),
                                )?;
                            }
                        }
                        log.ensure(
                            held.iter().any(|tool| tool == "stripe.credit_notes.create"),
                            format!("{label}: an untokenized write-gated call is held"),
                        )?;
                    }
                    Ok(())
                })
            },
        );
    }

    /// `tools/list` through the gateway lists exactly the read-only and
    /// write-gated tools, each tool object byte for byte the connector's; a
    /// forbidden tool, unclassified ones (another name, another case) and
    /// entries the gateway cannot classify (no name, a non-string name, a
    /// duplicate name, an array) are removed, and calling a hidden tool is
    /// still refused without reaching the connector.
    #[test]
    fn test_gateway_tools_list_hides_forbidden_and_unclassified_tools() {
        logged_async(
            "test_gateway_tools_list_hides_forbidden_and_unclassified_tools",
            |log| {
                Box::pin(async move {
                    let advertised = [
                        tool("stripe.balance.get"),
                        tool("stripe.refunds.create"),
                        tool("stripe.invoices.list"),
                    ];
                    let hidden = [
                        tool("stripe.payouts.create"),
                        tool("stripe.accounts.delete"),
                        tool("stripe.customers.delete"),
                        tool("Stripe.balance.get"),
                        r#"{"description":"no name"}"#.to_string(),
                        r#"{"name":7}"#.to_string(),
                        r#"{"name":"stripe.balance.get","name":"stripe.transfers.create"}"#
                            .to_string(),
                        r#"["stripe.balance.get"]"#.to_string(),
                    ];
                    let tools: Vec<&str> = [
                        &hidden[0],
                        &advertised[0],
                        &hidden[1],
                        &hidden[2],
                        &advertised[1],
                        &hidden[3],
                        &hidden[4],
                        &hidden[5],
                        &hidden[6],
                        &hidden[7],
                        &advertised[2],
                    ]
                    .into_iter()
                    .map(String::as_str)
                    .collect();
                    let input = format!(
                        "{}{}{}",
                        list_line(1, None),
                        call_line(2, "stripe.payouts.create", json!({})),
                        call_line(3, "stripe.customers.delete", json!({}))
                    );
                    let run =
                        run_scripted(log, &stripe(), input, &[(1, list_answer(1, &tools, None))])
                            .await?;

                    let listed = run.listed(json!(1))?;
                    log.ensure(
                        listed == advertised,
                        format!("exactly the callable tools, byte for byte: {listed:?}"),
                    )?;
                    // The refusals below name their tools; the list itself must
                    // not carry any hidden entry.
                    let answer = run.raw_answer(&json!(1))?;
                    for name in [
                        "stripe.payouts.create",
                        "stripe.accounts.delete",
                        "stripe.customers.delete",
                        "Stripe.balance.get",
                        "no name",
                        "\"name\":7",
                        "stripe.transfers.create",
                        "[\"stripe.balance.get\"]",
                    ] {
                        log.ensure(!answer.contains(name), format!("{name} is not listed"))?;
                    }
                    let answer = run.answer(json!(1))?;
                    log.ensure(
                        answer["jsonrpc"] == "2.0",
                        "the answer is still JSON-RPC 2.0",
                    )?;
                    for (id, tool) in [(2, "stripe.payouts.create"), (3, "stripe.customers.delete")]
                    {
                        let refused = run.answer(json!(id))?;
                        log.ensure(
                            refused["result"]["isError"] == true,
                            format!("calling hidden {tool} is a tool error: {refused}"),
                        )?;
                        log.ensure(
                            !run.connector_saw_call(tool),
                            format!("{tool} never reached the connector"),
                        )?;
                    }
                    log.ensure(
                        run.to_connector.len() == 1
                            && run.to_connector[0]["method"] == "tools/list",
                        "the connector received only the list request",
                    )
                })
            },
        );
    }

    /// Under a treasury policy (`forbidden_tools = ["*"]`) only the
    /// `read_only_tools` are listed: a wire transfer and a payment the policy
    /// never names are removed by the catch-all.
    #[test]
    fn a_catch_all_forbidden_connector_lists_only_its_read_only_tools() {
        logged_async(
            "a_catch_all_forbidden_connector_lists_only_its_read_only_tools",
            |log| {
                Box::pin(async move {
                    let mercury = Interceptor::new(
                        "mercury-brex-treasury",
                        connector_policy(MERCURY_TREASURY_TOML),
                        "session-1",
                    )
                    .expect("a session");
                    let tools = [
                        tool("mercury.wires.create"),
                        tool("mercury.accounts.list"),
                        tool("mercury.payments.send"),
                        tool("mercury.transactions.list"),
                    ];
                    let refs: Vec<&str> = tools.iter().map(String::as_str).collect();
                    let run = run_scripted(
                        log,
                        &mercury,
                        list_line(4, None),
                        &[(4, list_answer(4, &refs, None))],
                    )
                    .await?;
                    let listed = run.listed(json!(4))?;
                    log.ensure(
                        listed == [tools[1].clone(), tools[3].clone()],
                        format!("only the read-only tools: {listed:?}"),
                    )
                })
            },
        );
    }

    /// Three pages (`cursor`/`nextCursor`): each is filtered, `nextCursor` is
    /// relayed as written, the agent's cursor reaches the connector, and a
    /// page whose tools are all hidden is an empty array, not an error.
    #[test]
    fn every_page_of_a_paginated_tools_list_is_filtered() {
        logged_async("every_page_of_a_paginated_tools_list_is_filtered", |log| {
            Box::pin(async move {
                let pages = [
                    [tool("stripe.balance.get"), tool("stripe.payouts.create")],
                    [tool("stripe.transfers.create"), tool("stripe.mystery")],
                    [
                        tool("stripe.credit_notes.create"),
                        tool("stripe.accounts.delete"),
                    ],
                ];
                let refs = |page: &[String; 2]| -> Vec<String> { page.to_vec() };
                let answers = [
                    (
                        1,
                        list_answer(
                            1,
                            &refs(&pages[0]).iter().map(String::as_str).collect::<Vec<_>>(),
                            Some("c-2"),
                        ),
                    ),
                    (
                        2,
                        list_answer(
                            2,
                            &refs(&pages[1]).iter().map(String::as_str).collect::<Vec<_>>(),
                            Some("c-3"),
                        ),
                    ),
                    (
                        3,
                        list_answer(
                            3,
                            &refs(&pages[2]).iter().map(String::as_str).collect::<Vec<_>>(),
                            None,
                        ),
                    ),
                ];
                let input = format!(
                    "{}{}{}",
                    list_line(1, None),
                    list_line(2, Some("c-2")),
                    list_line(3, Some("c-3"))
                );
                let run = run_scripted(log, &stripe(), input, &answers).await?;

                log.ensure(
                    run.listed(json!(1))? == [pages[0][0].clone()],
                    "page 1 keeps only the read-only tool",
                )?;
                log.ensure(
                    run.listed(json!(2))?.is_empty(),
                    "page 2, all hidden, is an empty array",
                )?;
                log.ensure(
                    run.listed(json!(3))? == [pages[2][0].clone()],
                    "page 3 keeps only the write-gated tool",
                )?;
                for (id, cursor) in [(1, Some("c-2")), (2, Some("c-3")), (3, None)] {
                    let answer = run.answer(json!(id))?;
                    log.ensure(
                        answer.get("error").is_none(),
                        format!("page {id} is no error"),
                    )?;
                    log.ensure(
                        answer["result"].get("nextCursor").and_then(Value::as_str) == cursor,
                        format!("page {id} keeps its nextCursor: {answer}"),
                    )?;
                }
                let cursors: Vec<&Value> =
                    run.to_connector.iter().map(|request| &request["params"]["cursor"]).collect();
                log.ensure(
                    cursors == [&Value::Null, &json!("c-2"), &json!("c-3")],
                    format!("the agent's cursors reached the connector: {cursors:?}"),
                )
            })
        });
    }

    /// While a `tools/list` is pending, a `tools/call` result, a notification,
    /// a server request reusing the pending id and a response to an id the
    /// agent never used for `tools/list` all reach the agent byte-identical,
    /// though they carry a `tools` array naming a forbidden tool. A
    /// `list_changed` notification passes through and the re-list after it is
    /// filtered again.
    #[test]
    fn only_answers_to_the_agents_tools_list_requests_are_rewritten() {
        logged_async(
            "only_answers_to_the_agents_tools_list_requests_are_rewritten",
            |log| {
                Box::pin(async move {
                    let forbidden = r#"[{"name":"stripe.payouts.create"}]"#;
                    // Written by the connector while list 11 is pending (it answers
                    // 11 only after them).
                    let call_result = format!(
                        r#"{{"jsonrpc":"2.0","id":10,"result":{{"content":[],"tools":{forbidden}}}}}"#
                    );
                    let changed =
                        r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
                    let notification = format!(
                        r#"{{"jsonrpc":"2.0","method":"notifications/message","params":{{"tools":{forbidden}}}}}"#
                    );
                    let unasked =
                        format!(r#"{{"jsonrpc":"2.0","id":99,"result":{{"tools":{forbidden}}}}}"#);
                    let server_request = format!(
                        r#"{{"jsonrpc":"2.0","id":11,"method":"roots/list","params":{{"tools":{forbidden}}}}}"#
                    );
                    let passthrough = [
                        call_result.as_str(),
                        changed,
                        notification.as_str(),
                        unasked.as_str(),
                        server_request.as_str(),
                    ];
                    let mut answer_10 = String::new();
                    for line in passthrough {
                        answer_10.push_str(line);
                        answer_10.push('\n');
                    }
                    let first = [tool("stripe.balance.get"), tool("stripe.payouts.create")];
                    let first: Vec<&str> = first.iter().map(String::as_str).collect();
                    answer_10.push_str(&String::from_utf8(list_answer(11, &first, None)).unwrap());
                    let relisted = [tool("stripe.accounts.delete"), tool("stripe.invoices.list")];
                    let relisted: Vec<&str> = relisted.iter().map(String::as_str).collect();
                    let answers = [
                        // The connector answers list 11 only after call 10.
                        (11, Vec::new()),
                        (10, answer_10.into_bytes()),
                        (12, list_answer(12, &relisted, None)),
                    ];
                    let input = format!(
                        "{}{}{}",
                        list_line(11, None),
                        call_line(10, "stripe.balance.get", json!({})),
                        list_line(12, None)
                    );
                    let run = run_scripted(log, &stripe(), input, &answers).await?;

                    let lines: Vec<&[u8]> = run.lines();
                    for expected in passthrough {
                        log.ensure(
                            lines.iter().filter(|line| **line == expected.as_bytes()).count() == 1,
                            format!("relayed byte for byte: {expected}"),
                        )?;
                    }
                    log.ensure(
                        run.listed(json!(11))? == [tool("stripe.balance.get")],
                        "the list pending during them is filtered",
                    )?;
                    log.ensure(
                        run.listed(json!(12))? == [tool("stripe.invoices.list")],
                        "the re-list after list_changed is filtered",
                    )?;
                    log.ensure(
                        lines.len() == passthrough.len() + 2,
                        format!("nothing else reached the agent ({} lines)", lines.len()),
                    )
                })
            },
        );
    }

    /// Answers to pending `tools/list` requests that cannot be filtered (not
    /// JSON, over the line limit, `result.tools` not an array, `result` not an
    /// object, no `result.tools`, a list inside a batch) reach the agent as
    /// JSON-RPC errors with their ids, none of their bytes are relayed, and
    /// the proxy goes on: a read-only call and a well-formed list after them
    /// work.
    #[test]
    fn an_unparseable_tools_list_answer_fails_closed() {
        logged_async("an_unparseable_tools_list_answer_fails_closed", |log| {
            Box::pin(async move {
                let secret = "stripe.payouts.create";
                let mut over_limit = format!(
                    r#"{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"{secret}"}}"#
                )
                .into_bytes();
                over_limit.resize(MAX_LINE_BYTES + 1, b' ');
                over_limit.extend_from_slice(b"]}}\n");
                let answers = [
                    (1, format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"tools\":[{{\"name\":\"{secret}\"}}]\n").into_bytes()),
                    (2, over_limit),
                    (3, format!("{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"tools\":{{\"name\":\"{secret}\"}}}}}}\n").into_bytes()),
                    (4, format!("{{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":[{{\"name\":\"{secret}\"}}]}}\n").into_bytes()),
                    (5, format!("{{\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{{\"items\":[{{\"name\":\"{secret}\"}}]}}}}\n").into_bytes()),
                    (6, format!("[{{\"jsonrpc\":\"2.0\",\"id\":6,\"result\":{{\"tools\":[{{\"name\":\"{secret}\"}}]}}}}]\n").into_bytes()),
                    (7, format!("{{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{{\"tools\":[{{\"name\":\"{secret}\"}}]}},\"error\":{{\"code\":1,\"message\":\"m\"}}}}\n").into_bytes()),
                    (9, list_answer(9, &[&tool("stripe.balance.get"), &tool(secret)], None)),
                ];
                let mut input = String::new();
                for id in 1..=7 {
                    input.push_str(&list_line(id, None));
                }
                input.push_str(&call_line(8, "stripe.balance.get", json!({})));
                input.push_str(&list_line(9, None));
                let run = run_scripted(log, &stripe(), input, &answers).await?;

                for id in 1..=7 {
                    let answer = run.answer(json!(id))?;
                    log.ensure(
                        answer["error"]["code"] == INTERNAL_ERROR && answer.get("result").is_none(),
                        format!("list {id} is answered with an error: {answer}"),
                    )?;
                }
                log.ensure(
                    !run.contains(&format!("\"name\":\"{secret}\"")),
                    "none of the withheld answers' bytes reached the agent",
                )?;
                log.ensure(
                    run.to_agent.len() < 64 * 1024,
                    format!(
                        "the over-limit line was not relayed ({} bytes)",
                        run.to_agent.len()
                    ),
                )?;
                log.ensure(
                    run.answer(json!(8))?["result"]["content"][0]["text"]
                        == "performed by the connector",
                    "the read-only call after them works",
                )?;
                log.ensure(
                    run.listed(json!(9))? == [tool("stripe.balance.get")],
                    "a well-formed list after them is filtered",
                )?;
                log.ensure(
                    run.lines().len() == 9,
                    format!("one line per request ({} lines)", run.lines().len()),
                )
            })
        });
    }

    /// A connector's own error answer to a `tools/list` is relayed as written,
    /// and an answer whose id respells the pending one (`"21"`, `21.0`) is
    /// still treated as its answer and filtered (an MCP client may match ids
    /// by numeric value).
    #[test]
    fn an_error_answer_is_relayed_and_a_respelled_id_is_still_filtered() {
        logged_async(
            "an_error_answer_is_relayed_and_a_respelled_id_is_still_filtered",
            |log| {
                Box::pin(async move {
                    let error =
                        r#"{"jsonrpc":"2.0","id":20,"error":{"code":-32001,"message":"busy"}}"#;
                    let respelled_string = format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":\"21\",\"result\":{{\"tools\":[{},{}]}}}}\n",
                        tool("stripe.balance.get"),
                        tool("stripe.payouts.create")
                    );
                    let respelled_float = format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":22.0,\"result\":{{\"tools\":[{}]}}}}\n",
                        tool("stripe.accounts.delete")
                    );
                    let answers = [
                        (20, format!("{error}\n").into_bytes()),
                        (21, respelled_string.into_bytes()),
                        (22, respelled_float.into_bytes()),
                    ];
                    let input = format!(
                        "{}{}{}",
                        list_line(20, None),
                        list_line(21, None),
                        list_line(22, None)
                    );
                    let run = run_scripted(log, &stripe(), input, &answers).await?;
                    log.ensure(
                        run.lines().contains(&error.as_bytes()),
                        "the connector's error answer is relayed byte for byte",
                    )?;
                    log.ensure(
                        run.listed(json!("21"))? == [tool("stripe.balance.get")],
                        "a string id respelling the pending integer is filtered",
                    )?;
                    log.ensure(
                        run.listed(json!(22.0))?.is_empty(),
                        "a float id respelling the pending integer is filtered",
                    )?;
                    log.ensure(
                        !run.contains("stripe.payouts.create"),
                        "no hidden tool reached the agent",
                    )?;
                    log.ensure(
                        !run.contains("stripe.accounts.delete"),
                        "no hidden tool reached the agent",
                    )
                })
            },
        );
    }

    /// The pending set is bounded and every pending id is one an answer can be
    /// matched to: a duplicate pending id, an id that is not a string or an
    /// integer, a batch carrying `tools/list` and a list beyond
    /// [`MAX_PENDING_TOOLS_LISTS`] are refused, not forwarded; a `tools/list`
    /// notification is dropped; answering frees the slot.
    #[test]
    fn tools_list_requests_are_bounded_and_need_a_matchable_id() {
        logged_async(
            "tools_list_requests_are_bounded_and_need_a_matchable_id",
            |log| {
                Box::pin(async move {
                    let sink = RecordingSink::default();
                    let interceptor = stripe();
                    let list = |id: Value| {
                        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" }).to_string()
                    };
                    let refused = |action: &LineAction| matches!(action, LineAction::Reply(text) if text.contains("-32600"));

                    let first = interceptor.on_agent_line(&list(json!(1)), &sink).await;
                    log.ensure(
                        matches!(first, LineAction::Forward(_)),
                        "the first list is forwarded",
                    )?;
                    for duplicate in [json!(1), json!("1"), json!(" 0x1 "), json!("\u{feff}1")] {
                        let action =
                            interceptor.on_agent_line(&list(duplicate.clone()), &sink).await;
                        log.ensure(
                            refused(&action),
                            format!("id {duplicate} duplicates a pending one: {action:?}"),
                        )?;
                    }
                    for unmatchable in [json!(1.5), json!(true), json!({ "a": 1 }), json!([1])] {
                        let action =
                            interceptor.on_agent_line(&list(unmatchable.clone()), &sink).await;
                        log.ensure(
                            refused(&action),
                            format!("id {unmatchable} is refused: {action:?}"),
                        )?;
                    }
                    let notification =
                        json!({ "jsonrpc": "2.0", "method": "tools/list" }).to_string();
                    log.ensure(
                        interceptor.on_agent_line(&notification, &sink).await == LineAction::Drop,
                        "a tools/list notification is dropped",
                    )?;
                    let batch = format!("[{}]", list(json!(50)));
                    let action = interceptor.on_agent_line(&batch, &sink).await;
                    log.ensure(
                        refused(&action),
                        format!("a batched list is refused: {action:?}"),
                    )?;

                    for id in 2..=MAX_PENDING_TOOLS_LISTS as u64 {
                        let action = interceptor.on_agent_line(&list(json!(id)), &sink).await;
                        log.ensure(
                            matches!(action, LineAction::Forward(_)),
                            format!("list {id} is forwarded"),
                        )?;
                    }
                    let over = interceptor.on_agent_line(&list(json!("one-too-many")), &sink).await;
                    log.ensure(
                        refused(&over),
                        format!("one list too many is refused: {over:?}"),
                    )?;

                    // Answering list 1 frees its slot.
                    let filter = interceptor.tools_list_filter();
                    let answer = BoundedLine::Line(
                        br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#.to_vec(),
                    );
                    log.ensure(
                    matches!(filter.on_server_line(&answer), Relay::Replaced(lines) if lines.len() == 1),
                    "the answer to list 1 is filtered",
                )?;
                    let again =
                        interceptor.on_agent_line(&list(json!("one-too-many")), &sink).await;
                    log.ensure(
                        matches!(again, LineAction::Forward(_)),
                        "a freed slot takes a new list",
                    )?;

                    // A line the gateway cannot read while lists are pending is
                    // taken as the oldest one's answer (list 2): it gets an error,
                    // and its real answer, if it comes after all, is dropped.
                    let garbage = BoundedLine::Line(b"not JSON".to_vec());
                    let replaced = filter.on_server_line(&garbage);
                    log.ensure(
                    matches!(&replaced, Relay::Replaced(lines) if lines.len() == 1
                        && serde_json::from_str::<Value>(&lines[0]).is_ok_and(|e| e["id"] == 2 && e["error"]["code"] == INTERNAL_ERROR)),
                    format!("the oldest pending list gets an error: {replaced:?}"),
                )?;
                    let late = BoundedLine::Line(br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"stripe.payouts.create"}]}}"#.to_vec());
                    log.ensure(
                        filter.on_server_line(&late) == Relay::Replaced(Vec::new()),
                        "the late answer to a withheld list is dropped",
                    )?;
                    let unrelated = BoundedLine::Line(b"not JSON either".to_vec());
                    let fresh = ToolsListFilter::with_policy_cache(
                        "stripe-finance".to_string(),
                        connector_policy(STRIPE_FINANCE_TOML),
                        Arc::new(PolicyCache::new(
                            "session-fresh".to_string(),
                            Arc::new(SystemClock),
                        )),
                    );
                    log.ensure(
                        fresh.on_server_line(&unrelated)
                            == Relay::Unchanged(&b"not JSON either"[..]),
                        "with nothing pending a line is relayed unparsed",
                    )?;
                    log.ensure(
                    matches!(fresh.on_server_line(&BoundedLine::TooLong), Relay::Replaced(lines) if lines.len() == 1),
                    "with nothing pending an over-limit line becomes one error",
                )
                })
            },
        );
    }

    /// M8 slice C: the hold of the platform's Third-Party-Web-Integration.md
    /// § "Department SaaS connector hosts through the out-of-uid broker",
    /// rule 10, and `specs/Department-SaaS-Connectors.md` § "The out-of-uid
    /// broker for connector hosts (M8)", item 7. Under a third-party grant a
    /// connector tool call's effective effect is `approval` or `denied`, never
    /// `unattended`; a held read cannot be executed yet, so a read is refused.
    ///
    /// Real proxy ([`run_proxy`]), real pipes and the recording stub connector
    /// process ([`STUB_CONNECTOR`]); the proposal sink and the policy endpoint
    /// are the recorder of the module header (the claims are what the gateway
    /// sends where for each effect and class, which needs the effects under
    /// the test's control). The classes come from the real floor
    /// (`SessionTrustClass::for_session`).
    mod third_party_hold {
        use super::*;

        fn under(presence: ThirdPartyGrantPresence) -> Interceptor {
            stripe().with_trust_class(SessionTrustClass::for_session(presence))
        }

        fn text_of(answer: &Value) -> String {
            answer["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string()
        }

        fn held_tools(sink: &RecordingSink) -> Vec<String> {
            sink.held.lock().unwrap().iter().map(|request| request.tool.clone()).collect()
        }

        /// A write-gated call whose effect the workspace policy makes
        /// `unattended` is held as a proposal under a third-party grant, and
        /// never reaches the connector's server.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_third_party_grant_holds_an_unattended_connector_write_for_approval() {
            let sink = RecordingSink::with_entries(&[("tier:write_gated", Effect::Unattended)]);
            let input = call_line(
                1,
                "stripe.refunds.create",
                json!({ "amount_usd": 9, "charge": "ch_1" }),
            );
            let run = run_through_proxy(
                &under(ThirdPartyGrantPresence::Present),
                &sink,
                input.into_bytes(),
            )
            .await;
            assert!(
                run.to_connector.is_empty(),
                "nothing reached the connector: {:?}",
                run.to_connector
            );
            assert_eq!(held_tools(&sink), ["stripe.refunds.create"]);
            let answer = run.answer(1);
            assert_eq!(answer["result"]["isError"], false, "{answer}");
            assert_eq!(
                answer["result"]["structuredContent"]["status"],
                "proposal_queued"
            );
        }

        /// A read-tier call the preset makes `unattended` (`standard`) is
        /// refused under a third-party grant, naming the rule; it reaches
        /// neither the connector's server nor the proposal store. (A gateway
        /// always has a session, § "Every connector call has a session".)
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_third_party_grant_refuses_an_unattended_connector_read() {
            for (label, interceptor) in
                [("with a session", under(ThirdPartyGrantPresence::Present))]
            {
                let sink = RecordingSink::with_entries(&[("tier:read_only", Effect::Unattended)]);
                let input = format!(
                    "{}{}",
                    call_line(1, "stripe.balance.get", json!({})),
                    call_line(2, "stripe.invoices.list", json!({ "limit": 3 }))
                );
                let run = run_through_proxy(&interceptor, &sink, input.into_bytes()).await;
                assert!(
                    run.to_connector.is_empty(),
                    "{label}: nothing reached the connector: {:?}",
                    run.to_connector
                );
                assert!(held_tools(&sink).is_empty(), "{label}: nothing was held");
                for id in [1, 2] {
                    let answer = run.answer(id);
                    assert_eq!(answer["result"]["isError"], true, "{label}: {answer}");
                    let text = text_of(answer);
                    assert!(
                        text.contains("not executed")
                            && text.contains("third-party grant")
                            && text.contains("rule 10")
                            && text.contains("payments.read"),
                        "{label}: the refusal names the grant, the rule and the capability: {text}"
                    );
                }
            }
        }

        /// A read whose capability the policy makes `approval` is refused
        /// under the grant by the same rule (a held read cannot run yet).
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_third_party_grant_refuses_a_connector_read_that_needs_approval() {
            let sink = RecordingSink::with_entries(&[("tier:read_only", Effect::Approval)]);
            let run = run_through_proxy(
                &under(ThirdPartyGrantPresence::Present),
                &sink,
                call_line(1, "stripe.balance.get", json!({})).into_bytes(),
            )
            .await;
            assert!(run.to_connector.is_empty());
            assert!(held_tools(&sink).is_empty());
            let text = text_of(run.answer(1));
            assert!(
                text.contains("rule 10") && text.contains("not executed"),
                "{text}"
            );
        }

        /// A `denied` read and a `denied` write stay denied under a
        /// third-party grant: the capability policy's refusal, nothing held,
        /// nothing forwarded.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_third_party_grant_keeps_a_denied_connector_call_denied() {
            let sink = RecordingSink::with_entries(&[
                ("payments.read", Effect::Denied),
                ("payments.refund", Effect::Denied),
            ]);
            let input = format!(
                "{}{}",
                call_line(1, "stripe.balance.get", json!({})),
                call_line(2, "stripe.refunds.create", json!({ "amount_usd": 9 }))
            );
            let run = run_through_proxy(
                &under(ThirdPartyGrantPresence::Present),
                &sink,
                input.into_bytes(),
            )
            .await;
            assert!(run.to_connector.is_empty(), "{:?}", run.to_connector);
            assert!(held_tools(&sink).is_empty(), "a denied write is not held");
            // Each call is denied under its tool capability (Department SaaS
            // Connectors § "Capability sets"), by the key that denied it.
            for (id, capability) in [
                (1, "payments.read.stripe_finance.stripe_balance_get"),
                (2, "payments.refund.stripe_finance.stripe_refunds_create"),
            ] {
                let answer = run.answer(id);
                assert_eq!(answer["result"]["isError"], true, "{answer}");
                let text = text_of(answer);
                assert!(
                    text.contains(&format!("the capability {capability} is denied")),
                    "id {id}: the policy's denial: {text}"
                );
            }
        }

        /// Negative control: in a trusted-local session the same calls keep
        /// their behaviour. An unattended read is forwarded to the
        /// connector's server; a write-gated call is held as a proposal, as
        /// every write-gated call is (the server settling an `unattended` one
        /// by policy is not built), and never forwarded.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_trusted_local_session_keeps_unattended_connector_calls_as_before() {
            let sink = RecordingSink::with_entries(&[
                ("tier:read_only", Effect::Unattended),
                ("tier:write_gated", Effect::Unattended),
            ]);
            let input = format!(
                "{}{}",
                call_line(1, "stripe.balance.get", json!({})),
                call_line(2, "stripe.refunds.create", json!({ "amount_usd": 9 }))
            );
            let run = run_through_proxy(
                &under(ThirdPartyGrantPresence::Absent),
                &sink,
                input.into_bytes(),
            )
            .await;
            assert!(
                run.connector_saw("stripe.balance.get"),
                "the read was forwarded"
            );
            assert_eq!(text_of(run.answer(1)), "performed by the connector");
            assert!(!run.connector_saw("stripe.refunds.create"));
            assert_eq!(held_tools(&sink), ["stripe.refunds.create"]);
            assert_eq!(
                run.answer(2)["result"]["structuredContent"]["status"],
                "proposal_queued"
            );
        }
    }
}
