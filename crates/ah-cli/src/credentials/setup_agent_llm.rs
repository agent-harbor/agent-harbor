// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`LlmSetupPolicy`]: the Tier-2 forwarding-setup agent's model, wired to
//! the deployment's LLM API proxy (`specs/Email-Login-Link-Forwarding.md`
//! § 5, "Architecture", "Redaction" and "Part T2B implementation notes";
//! Credential-Automation M23 part T2B).
//!
//! The policy is the only non-deterministic component of the setup agent and
//! holds no authority: the harness (`ah_credentials::forwarding_setup::agent`)
//! validates and executes every call it proposes, and the gate verifies the
//! result. This module only turns the harness's transcript into an OpenAI
//! chat-completions request with native function calling
//! (<https://platform.openai.com/docs/guides/function-calling>,
//! <https://platform.openai.com/docs/api-reference/chat/create>) and the
//! model's answer back into a [`PolicyReply`]:
//!
//! * **Endpoint.** The one `ah ask` pins local agents to
//!   ([`crate::ask_engine::CliAskService`]): the deployment's LLM API proxy
//!   (`AH_DEFAULT_LLM_PROVIDER_URL`, the environment form of
//!   `execution.default_llm_provider_url`), the credential an
//!   `[[llm-provider]]` preset declares for that URL or else the proxy's
//!   placeholder (the proxy holds the provider credential), and the model
//!   `--llm-model` names or else the deployment's default
//!   (`AH_DEFAULT_LLM_PROVIDER_MODEL`, the form of `execution.default_model`).
//!   No endpoint is `no-llm-endpoint`, refused before anything is created.
//! * **Request.** The fixed system message, a fixed opening user message,
//!   then the transcript: each call the model made as an assistant message
//!   with its `tool_calls`, each observation as a `tool` message whose page
//!   content the harness already put under `untrusted_page_content`, and
//!   exactly the Tier-2 tool schema in `tools`. A text-only turn is replayed
//!   as assistant text, the harness's rejection of it as a user message.
//! * **Outbound scan.** The serialized request is scanned for the run's
//!   secrets (the login address, its local part, codes, sensitive values)
//!   before it is sent; a hit is not sent and ends the run
//!   ([`SetupPolicyError::OutboundSecret`]). The observations are already
//!   redacted, so a hit means a redaction failure.
//! * **Response.** The first choice's assistant message: its text through
//!   the shared [`ah_manager_agent::openai_chat`] helper, and its
//!   `tool_calls`. One call is the reply; none is a text-only turn; more than
//!   one is answered as a turn without a single call (the harness rejects and
//!   counts it, since every turn must make exactly one). Arguments that are
//!   not a JSON object reach the harness as they came, which rejects them as
//!   out of schema. The policy decides nothing else.
//! * **Through the proxy.** Subscription mode for Claude OAuth renames tool
//!   names (`read_text` → `ReadText_tool`, `llm_api_proxy::subscription_mode`)
//!   and does not rename them back; the policy maps such a name to the tool it
//!   stands for, and replays every call under its own name so the proxy's
//!   renaming stays consistent. The browser-backed providers'
//!   prompt-engineered tool calls (`llm_api_proxy::tool_calling`) arrive in
//!   the same OpenAI `tool_calls` shape. A backend that cannot make tool calls
//!   — one that refuses `tools`, or answers with tool calls written out as
//!   text — is refused with `model-without-tool-calls`
//!   ([`SetupPolicyError::ToolCallsUnsupported`]) rather than degraded to
//!   parsing prose.
//! * **Logging.** Method, turn number, sizes, status and the number of tool
//!   calls only: no message body, no page content, no model text.

use std::sync::Mutex;
use std::time::Duration;

use ah_config_types::llm_provider::LlmProviderPreset;
use ah_credentials::forwarding_setup::agent::tools::tool_names;
use ah_credentials::forwarding_setup::agent::{
    AgentSetupError, AgentTurn, PolicyReply, RawToolCall, SetupAgentPolicy, SetupPolicyError,
    TranscriptEntry,
};
use ah_manager_agent::openai_chat::{first_choice_message, message_text};
use serde_json::{Value, json};
use tracing::debug;
use zeroize::Zeroizing;

use crate::ask_engine::CliAskService;

/// The environment form of `execution.default_llm_provider_url`: the
/// deployment's LLM API proxy (the daemon reads the same variable).
pub const LLM_PROVIDER_URL_ENV: &str = "AH_DEFAULT_LLM_PROVIDER_URL";
/// The environment form of `execution.default_model`.
pub const LLM_PROVIDER_MODEL_ENV: &str = "AH_DEFAULT_LLM_PROVIDER_MODEL";

/// The opening user message (fixed; no page content).
pub const OPENING_MESSAGE: &str = "Begin the forwarding setup described in the system message. \
     The setup window is open on the web-mail's settings page; call outline to read it.";

/// Text the model's message carries when it wrote its tool calls out
/// instead of making them: the markers of the proxy's prompt-engineered
/// protocol (`llm_api_proxy::tool_calling`), which the proxy turns into
/// `tool_calls` when it can.
const TEXT_TOOL_CALL_MARKERS: &[&str] = &["<tool_call>", "<function_call>"];

/// Where the setup agent's model is, and how to reach it (module
/// documentation).
#[derive(Clone)]
pub struct SetupLlmEndpoint {
    /// The base URL `chat/completions` is joined onto (the proxy).
    pub base_url: String,
    /// The model requested.
    pub model: String,
    /// The credential presented to the proxy: a deployment-configured key,
    /// or the proxy's placeholder.
    api_key: Zeroizing<String>,
    /// Whether `api_key` is the placeholder (the proxy holds the credential).
    pub key_is_placeholder: bool,
}

impl std::fmt::Debug for SetupLlmEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupLlmEndpoint")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("key_is_placeholder", &self.key_is_placeholder)
            .finish_non_exhaustive()
    }
}

impl SetupLlmEndpoint {
    /// The chat-completions URL.
    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }
}

/// Resolve the setup agent's endpoint (module documentation) from `lookup`
/// (the process environment in production: `|name| std::env::var(name).ok()`),
/// the deployment's `[[llm-provider]]` presets, and `--llm-model`.
///
/// `no-llm-endpoint` when no proxy URL is configured; `invalid-request` when
/// the URL is not an `http(s)` URL, or no model is named by `--llm-model` or
/// the deployment.
pub fn resolve_setup_llm_endpoint(
    lookup: &dyn Fn(&str) -> Option<String>,
    presets: &[LlmProviderPreset],
    llm_model: Option<&str>,
) -> Result<SetupLlmEndpoint, AgentSetupError> {
    let non_empty =
        |name: &str| lookup(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let url = non_empty(LLM_PROVIDER_URL_ENV);
    let configured_key = CliAskService::configured_key_for(presets, url.as_deref());
    let endpoint = CliAskService::endpoint_with_credential(
        url,
        non_empty(LLM_PROVIDER_MODEL_ENV),
        configured_key,
    )
    .ok_or(AgentSetupError::NoLlmEndpoint)?;
    let parsed = url::Url::parse(&endpoint.base_url)
        .map_err(|_| AgentSetupError::Invalid(format!("{LLM_PROVIDER_URL_ENV} is not a URL")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(AgentSetupError::Invalid(format!(
            "{LLM_PROVIDER_URL_ENV} must be an http or https URL"
        )));
    }
    let model = llm_model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .or(endpoint.model.clone())
        .ok_or_else(|| {
            AgentSetupError::Invalid(format!(
                "the setup agent needs a model: pass --llm-model, or configure the deployment's \
                 default model ({LLM_PROVIDER_MODEL_ENV} / execution.default_model)"
            ))
        })?;
    let key_is_placeholder = endpoint.api_key.is_placeholder();
    Ok(SetupLlmEndpoint {
        base_url: endpoint.base_url.trim_end_matches('/').to_string(),
        model,
        api_key: Zeroizing::new(endpoint.api_key.value().unwrap_or_default().to_string()),
        key_is_placeholder,
    })
}

/// What the policy remembers between turns: the model's own id of each call
/// it returned, in order, so the conversation it replays names the calls as
/// the model (or the proxy's scenario playback) did.
#[derive(Default)]
struct PolicyState {
    /// One entry per reply (a call or a text-only turn), in order.
    call_ids: Vec<Option<String>>,
    /// Requests sent (for the log line).
    turns: u32,
}

/// The LLM-backed [`SetupAgentPolicy`] (module documentation).
pub struct LlmSetupPolicy {
    client: reqwest::Client,
    endpoint: SetupLlmEndpoint,
    state: Mutex<PolicyState>,
}

impl std::fmt::Debug for LlmSetupPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmSetupPolicy")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl LlmSetupPolicy {
    /// A policy speaking to `endpoint`. `request_timeout` bounds one HTTP
    /// request (the harness's per-turn timeout bounds the turn as well).
    pub fn new(endpoint: SetupLlmEndpoint, request_timeout: Duration) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(request_timeout)
            .build()
            .map_err(|e| anyhow::anyhow!("build the model client: {e}"))?;
        Ok(Self {
            client,
            endpoint,
            state: Mutex::default(),
        })
    }

    /// The endpoint.
    pub fn endpoint(&self) -> &SetupLlmEndpoint {
        &self.endpoint
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PolicyState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The tool a returned name stands for: the name itself, or the tool whose
/// Claude-OAuth subscription rename (`llm_api_proxy::transform_tool_name`) it
/// is. Anything else is returned unchanged, for the harness to reject.
pub fn canonical_tool_name(name: &str) -> String {
    let names = tool_names();
    if names.iter().any(|n| n == name) {
        return name.to_string();
    }
    names
        .into_iter()
        .find(|n| llm_api_proxy::transform_tool_name(n) == name)
        .unwrap_or_else(|| name.to_string())
}

/// The arguments of a call as the wire carries them (a JSON string).
fn arguments_text(arguments: &Value) -> String {
    match arguments {
        // Arguments that were not JSON reach the harness as the string the
        // model sent; replay them as sent.
        Value::String(raw) => raw.clone(),
        Value::Null => "{}".to_string(),
        other => other.to_string(),
    }
}

/// The chat messages for `turn` (module documentation). `call_ids[k]` is the
/// model's id of the `k`-th reply.
pub fn chat_messages(turn: &AgentTurn<'_>, call_ids: &[Option<String>]) -> Vec<Value> {
    let mut messages = vec![
        json!({ "role": "system", "content": turn.system }),
        json!({ "role": "user", "content": OPENING_MESSAGE }),
    ];
    // The wire id of each harness id that was a call.
    let mut wire_ids: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut reply = 0usize;
    for entry in turn.transcript {
        match entry {
            TranscriptEntry::Call { id, call, text } => {
                let wire = call_ids.get(reply).cloned().flatten().unwrap_or_else(|| id.clone());
                reply += 1;
                messages.push(json!({
                    "role": "assistant",
                    "content": text.clone().filter(|t| !t.is_empty()),
                    "tool_calls": [{
                        "id": wire,
                        "type": "function",
                        "function": { "name": call.name, "arguments": arguments_text(&call.arguments) },
                    }],
                }));
                wire_ids.insert(id.as_str(), wire);
            }
            TranscriptEntry::Text { text, .. } => {
                reply += 1;
                let text = if text.trim().is_empty() {
                    "(no text)"
                } else {
                    text.as_str()
                };
                messages.push(json!({ "role": "assistant", "content": text }));
            }
            TranscriptEntry::Result { id, content } => match wire_ids.get(id.as_str()) {
                Some(wire) => messages.push(json!({
                    "role": "tool",
                    "tool_call_id": wire,
                    "content": content.to_string(),
                })),
                // The harness's answer to a turn without a call: its
                // rejection, which holds no page content.
                None => messages.push(json!({
                    "role": "user",
                    "content": json!({ "harness": content }).to_string(),
                })),
            },
        }
    }
    messages
}

/// The request body for `turn`.
pub fn request_body(model: &str, turn: &AgentTurn<'_>, call_ids: &[Option<String>]) -> Value {
    json!({
        "model": model,
        "stream": false,
        "messages": chat_messages(turn, call_ids),
        "tools": turn.tools,
    })
}

/// A parsed model answer: the reply and the model's id of its call.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedAnswer {
    /// The reply for the harness.
    pub reply: PolicyReply,
    /// The model's id of the call, when the reply is one.
    pub call_id: Option<String>,
    /// How many tool calls the message carried.
    pub tool_calls: usize,
}

/// Turn a chat-completions response body into a reply (module
/// documentation). Errors never quote the body.
pub fn parse_answer(value: &Value) -> Result<ParsedAnswer, SetupPolicyError> {
    let message = first_choice_message(value).ok_or_else(|| {
        SetupPolicyError::Provider("the model's answer has no assistant message".to_string())
    })?;
    let text = message_text(message).filter(|t| !t.trim().is_empty());
    let calls = match message.get("tool_calls") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(calls)) => calls.clone(),
        Some(_) => {
            return Err(SetupPolicyError::Provider(
                "the model's tool_calls is not a list".to_string(),
            ));
        }
    };
    if calls.is_empty() {
        if text
            .as_deref()
            .is_some_and(|t| TEXT_TOOL_CALL_MARKERS.iter().any(|m| t.contains(m)))
        {
            return Err(SetupPolicyError::ToolCallsUnsupported(
                "the backend wrote its tool calls out as text".to_string(),
            ));
        }
        return Ok(ParsedAnswer {
            reply: PolicyReply { text, call: None },
            call_id: None,
            tool_calls: 0,
        });
    }
    if calls.len() > 1 {
        // Every turn makes exactly one call; the harness rejects and counts a
        // turn without one, and the model sees why.
        return Ok(ParsedAnswer {
            reply: PolicyReply { text, call: None },
            call_id: None,
            tool_calls: calls.len(),
        });
    }
    let call = &calls[0];
    let function = call.get("function").ok_or_else(|| {
        SetupPolicyError::Provider("the model's tool call names no function".to_string())
    })?;
    let name = function.get("name").and_then(Value::as_str).ok_or_else(|| {
        SetupPolicyError::Provider("the model's tool call names no function".to_string())
    })?;
    let arguments = match function.get("arguments") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(raw)) if raw.trim().is_empty() => Value::Null,
        // The wire form: a JSON-encoded string. One that does not decode is
        // passed on as the string, which the harness rejects (malformed
        // arguments are a counted policy violation, not a provider error).
        Some(Value::String(raw)) => {
            serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.clone()))
        }
        // Some proxies decode the arguments for us.
        Some(other) => other.clone(),
    };
    Ok(ParsedAnswer {
        reply: PolicyReply {
            text,
            call: Some(RawToolCall {
                name: canonical_tool_name(name),
                arguments,
            }),
        },
        call_id: call.get("id").and_then(Value::as_str).map(str::to_string),
        tool_calls: 1,
    })
}

/// Whether an error answer refuses the `tools` parameter (the backend cannot
/// make tool calls). Reads the body only to classify it; it is not kept.
fn refuses_tools(status: reqwest::StatusCode, body: &[u8]) -> bool {
    matches!(status.as_u16(), 400 | 404 | 422 | 501)
        && String::from_utf8_lossy(body).to_ascii_lowercase().contains("tool")
}

#[async_trait::async_trait]
impl SetupAgentPolicy for LlmSetupPolicy {
    async fn next_turn(&self, turn: AgentTurn<'_>) -> Result<PolicyReply, SetupPolicyError> {
        let (body, number) = {
            let mut state = self.lock();
            state.turns += 1;
            (
                request_body(&self.endpoint.model, &turn, &state.call_ids),
                state.turns,
            )
        };
        let text = body.to_string();
        // The outbound scan (module documentation), before anything leaves.
        if turn.redactor.contains_secret(&text) {
            debug!(
                method = "POST",
                turn = number,
                "setup-agent model request withheld by the outbound scan"
            );
            return Err(SetupPolicyError::OutboundSecret);
        }
        debug!(
            method = "POST",
            turn = number,
            request_bytes = text.len(),
            messages = body["messages"].as_array().map_or(0, Vec::len),
            "setup-agent model request"
        );
        let response = self
            .client
            .post(self.endpoint.chat_completions_url())
            .bearer_auth(self.endpoint.api_key.as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(text)
            .send()
            .await
            .map_err(|e| {
                SetupPolicyError::Provider(if e.is_timeout() {
                    "the model endpoint did not answer in time".to_string()
                } else {
                    "the model endpoint could not be reached".to_string()
                })
            })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|_| {
            SetupPolicyError::Provider("the model endpoint's answer was cut off".to_string())
        })?;
        if !status.is_success() {
            debug!(
                turn = number,
                status = status.as_u16(),
                response_bytes = bytes.len(),
                "setup-agent model error"
            );
            if refuses_tools(status, &bytes) {
                return Err(SetupPolicyError::ToolCallsUnsupported(format!(
                    "it answered HTTP {} to a request with tools",
                    status.as_u16()
                )));
            }
            return Err(SetupPolicyError::Provider(format!(
                "the model endpoint answered HTTP {}",
                status.as_u16()
            )));
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
            SetupPolicyError::Provider("the model endpoint's answer is not JSON".to_string())
        })?;
        let parsed = parse_answer(&value)?;
        debug!(
            turn = number,
            status = status.as_u16(),
            response_bytes = bytes.len(),
            tool_calls = parsed.tool_calls,
            "setup-agent model answer"
        );
        self.lock().call_ids.push(parsed.call_id);
        Ok(parsed.reply)
    }
}

#[cfg(test)]
mod tests {
    use ah_credentials::forwarding_setup::agent::redact::Redactor;
    use ah_credentials::forwarding_setup::agent::tools::{parse_call, tool_schema};

    use super::*;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_string())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_endpoint_is_the_deployment_proxy_and_its_model() {
        let none = resolve_setup_llm_endpoint(&lookup(&[]), &[], None).unwrap_err();
        assert_eq!(none.code(), "no-llm-endpoint");
        let blank = resolve_setup_llm_endpoint(&lookup(&[(LLM_PROVIDER_URL_ENV, "  ")]), &[], None)
            .unwrap_err();
        assert_eq!(blank.code(), "no-llm-endpoint");
        let no_model = resolve_setup_llm_endpoint(
            &lookup(&[(LLM_PROVIDER_URL_ENV, "http://127.0.0.1:9/v1")]),
            &[],
            None,
        )
        .unwrap_err();
        assert_eq!(no_model.code(), "invalid-request");
        let not_http = resolve_setup_llm_endpoint(
            &lookup(&[(LLM_PROVIDER_URL_ENV, "ftp://proxy.example.test/v1")]),
            &[],
            Some("m"),
        )
        .unwrap_err();
        assert_eq!(not_http.code(), "invalid-request");
        let pairs = &[
            (LLM_PROVIDER_URL_ENV, "http://127.0.0.1:9/v1/"),
            (LLM_PROVIDER_MODEL_ENV, "deployment-model"),
        ];
        let endpoint = resolve_setup_llm_endpoint(&lookup(pairs), &[], None).unwrap();
        assert_eq!(endpoint.model, "deployment-model");
        assert!(endpoint.key_is_placeholder);
        assert_eq!(
            endpoint.chat_completions_url(),
            "http://127.0.0.1:9/v1/chat/completions"
        );
        // --llm-model overrides the deployment's default.
        let chosen = resolve_setup_llm_endpoint(&lookup(pairs), &[], Some("other-model")).unwrap();
        assert_eq!(chosen.model, "other-model");
        assert!(!format!("{chosen:?}").contains("ah-proxy-managed"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn subscription_renames_map_back_to_the_tools() {
        for name in tool_names() {
            let renamed = llm_api_proxy::transform_tool_name(&name);
            assert_ne!(renamed, name);
            assert_eq!(canonical_tool_name(&renamed), name, "{renamed}");
            assert_eq!(canonical_tool_name(&name), name);
        }
        assert_eq!(canonical_tool_name("get_cookies"), "get_cookies");
        // The subscription mode carries the tools (renamed) to the provider.
        let mut payload = json!({ "tools": tool_schema()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| json!({ "name": t["function"]["name"], "input_schema": t["function"]["parameters"] }))
            .collect::<Vec<_>>() });
        assert!(llm_api_proxy::transform_request_tool_names(&mut payload));
        assert_eq!(
            payload["tools"].as_array().unwrap().len(),
            tool_names().len()
        );
        assert_eq!(payload["tools"][1]["name"], "ReadText_tool");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_backed_tool_calls_parse_into_the_same_call() {
        use llm_api_proxy::converters::ApiFormat;
        use llm_api_proxy::tool_calling::{
            ParsedResponse, build_tool_call_response, parse_response,
        };
        let text = "I will open the rules.\n<tool_call>\n<tool_name>click</tool_name>\n\
                    <call_id>call_7</call_id>\n<arguments>{\"ref\": \"e7\"}</arguments>\n</tool_call>";
        let ParsedResponse::ToolCalls { calls, preamble } = parse_response(text) else {
            panic!("the proxy parses the call");
        };
        let response =
            build_tool_call_response(&calls, &preamble, "browser-model", ApiFormat::OpenAI);
        let parsed = parse_answer(&response).unwrap();
        assert_eq!(parsed.call_id.as_deref(), Some("call_7"));
        let call = parsed.reply.call.unwrap();
        assert_eq!(
            parse_call(&call).unwrap(),
            parse_call(&RawToolCall::new("click", json!({ "ref": "e7" }))).unwrap()
        );
        // Malformed arguments reach the harness as the raw string the proxy
        // kept, which it rejects as out of schema.
        let broken = "<tool_call><tool_name>click</tool_name><call_id>c</call_id>\
                      <arguments>{ref: e7</arguments></tool_call>";
        let ParsedResponse::ToolCalls { calls, preamble } = parse_response(broken) else {
            panic!("the proxy parses the call");
        };
        let response = build_tool_call_response(&calls, &preamble, "m", ApiFormat::OpenAI);
        let call = parse_answer(&response).unwrap().reply.call.unwrap();
        assert!(parse_call(&call).is_err());
        // Tool calls written out as text, not turned into tool_calls, are a
        // backend that cannot make them.
        let unconverted = json!({ "choices": [{ "message": { "content": text } }] });
        assert!(matches!(
            parse_answer(&unconverted),
            Err(SetupPolicyError::ToolCallsUnsupported(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn answers_become_replies() {
        let text_only = json!({ "choices": [{ "message": { "content": "thinking" } }] });
        let parsed = parse_answer(&text_only).unwrap();
        assert_eq!(parsed.reply.call, None);
        assert_eq!(parsed.reply.text.as_deref(), Some("thinking"));
        let two = json!({ "choices": [{ "message": { "content": null, "tool_calls": [
            { "id": "a", "type": "function", "function": { "name": "outline", "arguments": "{}" } },
            { "id": "b", "type": "function", "function": { "name": "outline", "arguments": "{}" } },
        ] } }] });
        let parsed = parse_answer(&two).unwrap();
        assert_eq!((parsed.reply.call.is_none(), parsed.tool_calls), (true, 2));
        let renamed = json!({ "choices": [{ "message": { "tool_calls": [
            { "id": "x", "type": "function", "function": { "name": "Outline_tool", "arguments": "" } },
        ] } }] });
        let parsed = parse_answer(&renamed).unwrap();
        assert_eq!(parsed.reply.call.unwrap().name, "outline");
        assert!(parse_answer(&json!({})).is_err());
        // An error answer that refuses the tools names a backend without tool
        // calls; any other is a provider error.
        let bad_request = reqwest::StatusCode::BAD_REQUEST;
        assert!(refuses_tools(
            bad_request,
            b"{\"error\":\"tools are not supported\"}"
        ));
        assert!(!refuses_tools(
            bad_request,
            b"{\"error\":\"context too long\"}"
        ));
        assert!(!refuses_tools(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            b"tool"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_conversation_replays_the_models_ids_and_wraps_page_content() {
        let redactor = Redactor::for_login_address("alice.login-0f3a9c2e7b@mail.example.test");
        let tools = tool_schema();
        let transcript = vec![
            TranscriptEntry::Call {
                id: "call-1".into(),
                call: RawToolCall::new("outline", json!({})),
                text: None,
            },
            TranscriptEntry::Result {
                id: "call-1".into(),
                content: json!({ "untrusted_page_content": { "elements": [] } }),
            },
            TranscriptEntry::Text {
                id: "call-2".into(),
                text: "hmm".into(),
            },
            TranscriptEntry::Result {
                id: "call-2".into(),
                content: json!({ "rejected": "every turn must call exactly one tool" }),
            },
        ];
        let turn = AgentTurn {
            system: "SYSTEM",
            tools: &tools,
            transcript: &transcript,
            redactor: &redactor,
        };
        let body = request_body("m", &turn, &[Some("model-id-1".into()), None]);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(
            messages[0],
            json!({ "role": "system", "content": "SYSTEM" })
        );
        assert_eq!(messages[2]["tool_calls"][0]["id"], "model-id-1");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "model-id-1");
        assert_eq!(
            messages[4],
            json!({ "role": "assistant", "content": "hmm" })
        );
        assert_eq!(messages[5]["role"], "user");
        assert_eq!(body["tools"], tool_schema());
    }
}
