// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared Agent Configuration's **read injection**
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "The read
//! injection"; SAC-AREQ9, SAC-AREQ10; milestone SAC-M16 phase 2c).
//!
//! A file the agent neither reads by itself nor can be configured to read
//! (the workspace's root `AGENTS.md`, for an agent whose `proxy-read` record
//! is `supported`) reaches the model as the agent's own tool result: the
//! proxy replaces the model's turn in one response with a call of the
//! agent's read tool on the file's absolute path. The operator's rule
//! governs every line of this module: the proxy only modifies LLM
//! **responses** before the agent receives them; it never rewrites a request,
//! never changes a response byte the agent has already received, and never
//! pastes a file's content into a response.
//!
//! # The decision, at request time
//!
//! [`decide`] is a pure function of one request (its wire and its JSON body;
//! nothing it reads is changed):
//!
//! - a request that declares no tools (a title or quota side request) is
//!   never edited ([`ReadDecision::NoTools`]);
//! - a value is **due** when its trigger fires and it is not **present**: its
//!   path is not the path argument of any read call in the history (an
//!   injected one, whose id has the reserved prefix, or the model's own), and
//!   the agent's own load marker for it (Claude Code's `Contents of <path>`)
//!   is not in the history. Phase 2c's only trigger is the session start: a
//!   root `AGENTS.md` is due in any tool-declaring request whose history does
//!   not hold it, so after a compaction drops it, it is due again;
//! - a request that does not declare the mapped read tool with a schema the
//!   record fills is not edited ([`ReadDecision::ToolNotDeclared`]), nor one
//!   whose response may not be replaced by tool calls (forced tool choice,
//!   structured output, an assistant prefill, several choices, tool choice
//!   `none`; [`ReadDecision::Suppressed`]).
//!
//! Because the decision reads only the request, a proxy restart loses
//! nothing. The one piece of state is the in-memory [`ReadLatch`] per
//! conversation ([`conversation_key`]) and file, held while an injecting
//! response is in flight, so two concurrent requests of one conversation do
//! not both inject the same file. It is released when that response ends,
//! whatever its outcome: once the injection is delivered, the agent's next
//! request carries the call and the file is present; when it was not, the
//! next trigger fires again.
//!
//! # The edit, at response time
//!
//! [`writer::ResponseEditor`] rewrites the response on its way to the agent,
//! per wire (Anthropic Messages and Chat Completions, SSE and JSON). OpenAI
//! Responses and Gemini are part 2: [`ReadWire::of`] answers `None` for them
//! and the decision is [`ReadDecision::WireNotImplemented`]. The edit is
//! recorded in the session's synthesized-turn ledger before the injected
//! bytes are released; an edit the ledger cannot record is never delivered.

pub mod writer;

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_domain_types::agent_config_delivery::{
    ANTHROPIC_READ_INJECTION_ID_PREFIX, ConversationRule, READ_INJECTION_ID_PREFIX, ReadInjection,
    ReadToolForm, ReadTrigger,
};
use serde_json::Value;

use crate::agent_config_delivery::{AgentConfigDelivery, ReadEventLevel};
use crate::monitor_bootstrap::RequestHeaders;
use crate::notification_injection::{NoteEndpoint, NoteWire};

pub use writer::{EditOutcome, EditRecord, InjectedCall, ResponseEditor};

// ---------------------------------------------------------------------------
// Wires
// ---------------------------------------------------------------------------

/// The wire protocols the read injection writes (phase 2c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadWire {
    /// Anthropic Messages (`POST /v1/messages`), SSE or JSON.
    AnthropicMessages,
    /// OpenAI Chat Completions (`POST …/chat/completions`), SSE or JSON.
    ChatCompletions,
}

impl ReadWire {
    /// The writer for `wire`, or `None` where none is implemented yet: OpenAI
    /// Responses and Gemini `streamGenerateContent` are SAC-M16 phase 2c part
    /// 2 (Proxy-Delivery.md § "The edited response", Per wire protocol).
    pub fn of(wire: NoteWire) -> Option<Self> {
        match wire {
            NoteWire::AnthropicMessages => Some(Self::AnthropicMessages),
            NoteWire::OpenAiChatCompletions => Some(Self::ChatCompletions),
            NoteWire::OpenAiResponses | NoteWire::GeminiGenerateContent => None,
        }
    }

    /// The wire as the ledger names it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicMessages => NoteWire::AnthropicMessages.as_str(),
            Self::ChatCompletions => NoteWire::OpenAiChatCompletions.as_str(),
        }
    }

    /// The reserved prefix of an injected call's id on this wire.
    pub fn id_prefix(self) -> &'static str {
        match self {
            Self::AnthropicMessages => ANTHROPIC_READ_INJECTION_ID_PREFIX,
            Self::ChatCompletions => READ_INJECTION_ID_PREFIX,
        }
    }

    fn note_wire(self) -> NoteWire {
        match self {
            Self::AnthropicMessages => NoteWire::AnthropicMessages,
            Self::ChatCompletions => NoteWire::OpenAiChatCompletions,
        }
    }
}

/// The inference wire `method` and `target` address, if any (the endpoints
/// the notification injection recognises: a base-URL prefix and a query are
/// allowed).
pub fn inference_wire(method: &str, target: &str) -> Option<NoteWire> {
    let path = match target.find("://") {
        Some(scheme_end) => {
            let rest = &target[scheme_end + 3..];
            rest.find('/').map_or("/", |slash| &rest[slash..])
        }
        None => target,
    };
    match crate::notification_injection::note_endpoint(method, path)? {
        NoteEndpoint::Inference(wire) => Some(wire),
        NoteEndpoint::FoldOnly(_) => None,
    }
}

// ---------------------------------------------------------------------------
// The history
// ---------------------------------------------------------------------------

/// One tool call in a request's history: an assistant turn's call, as the
/// agent replays it.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryCall {
    /// Its id (`tool_use` id, `tool_calls[].id`), when it has one.
    pub id: Option<String>,
    /// The tool it calls.
    pub name: String,
    /// Its arguments, parsed (a Chat Completions argument string that is not
    /// JSON is kept as a string).
    pub arguments: Value,
}

/// Every tool call of the assistant turns in `payload`'s history.
pub fn history_calls(wire: ReadWire, payload: &Value) -> Vec<HistoryCall> {
    let messages = payload.get("messages").and_then(Value::as_array).into_iter().flatten();
    let assistant =
        messages.filter(|message| message.get("role").and_then(Value::as_str) == Some("assistant"));
    let mut calls = Vec::new();
    match wire {
        ReadWire::AnthropicMessages => {
            for block in assistant
                .filter_map(|message| message.get("content").and_then(Value::as_array))
                .flatten()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
            {
                if let Some(name) = block.get("name").and_then(Value::as_str) {
                    calls.push(HistoryCall {
                        id: block.get("id").and_then(Value::as_str).map(str::to_string),
                        name: name.to_string(),
                        arguments: block.get("input").cloned().unwrap_or(Value::Null),
                    });
                }
            }
        }
        ReadWire::ChatCompletions => {
            for message in assistant {
                let tool_calls = message.get("tool_calls").and_then(Value::as_array);
                for call in tool_calls.into_iter().flatten() {
                    let function = call.get("function");
                    if let Some(name) = function.and_then(|f| f.get("name")).and_then(Value::as_str)
                    {
                        calls.push(HistoryCall {
                            id: call.get("id").and_then(Value::as_str).map(str::to_string),
                            name: name.to_string(),
                            arguments: chat_arguments(function.and_then(|f| f.get("arguments"))),
                        });
                    }
                }
                // The legacy single `function_call` of an assistant message.
                if let Some(function) = message.get("function_call") {
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        calls.push(HistoryCall {
                            id: None,
                            name: name.to_string(),
                            arguments: chat_arguments(function.get("arguments")),
                        });
                    }
                }
            }
        }
    }
    calls
}

/// A Chat Completions `arguments` value: a JSON string, parsed when it is
/// JSON.
fn chat_arguments(arguments: Option<&Value>) -> Value {
    match arguments {
        Some(Value::String(text)) => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
        }
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

/// An injected read the agent answered with an error (a refusal, or a file
/// gone or unreadable; Proxy-Delivery.md § Permissions and § Failure modes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErroredRead {
    /// The injected call's id.
    pub id: String,
    /// The start of the agent's result text.
    pub excerpt: String,
}

/// The results of injected reads in `payload` that the agent marked as
/// errors. Anthropic Messages marks them (`tool_result` with `is_error:
/// true`); a Chat Completions `tool` message carries no such mark, so none
/// is found there.
pub fn errored_injected_reads(wire: ReadWire, payload: &Value) -> Vec<ErroredRead> {
    if wire != ReadWire::AnthropicMessages {
        return Vec::new();
    }
    let messages = payload.get("messages").and_then(Value::as_array).into_iter().flatten();
    messages
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|block| {
            block.get("type").and_then(Value::as_str) == Some("tool_result")
                && block.get("is_error").and_then(Value::as_bool) == Some(true)
        })
        .filter_map(|block| {
            let id = block.get("tool_use_id").and_then(Value::as_str)?;
            id.starts_with(ANTHROPIC_READ_INJECTION_ID_PREFIX).then(|| ErroredRead {
                id: id.to_string(),
                excerpt: excerpt(block.get("content")),
            })
        })
        .collect()
}

/// The first 200 characters of a tool result's content (a string, or an
/// array of text blocks).
fn excerpt(content: Option<&Value>) -> String {
    let text = match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    text.chars().take(200).collect()
}

/// `path` with `.` components dropped and `..` applied, without touching
/// the filesystem: `/ws/./pkg/../AGENTS.md` names `/ws/AGENTS.md`.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other.as_os_str()),
        }
    }
    normal
}

/// Whether `call` reads `path` in `tool`'s form: a call of the read tool (or
/// any call with the reserved id prefix) whose path argument names `path`.
fn call_reads(tool: &ReadToolForm, prefix: &str, call: &HistoryCall, path: &Path) -> bool {
    let injected = call.id.as_deref().is_some_and(|id| id.starts_with(prefix));
    if call.name != tool.name && !injected {
        return false;
    }
    let Some(argument) = call.arguments.get(&tool.path_argument).and_then(Value::as_str) else {
        return false;
    };
    let path_text = path.to_string_lossy();
    match &tool.path_template {
        Some(_) => argument == tool.path_argument_value(&path_text),
        None => {
            argument == path_text
                || (Path::new(argument).is_absolute()
                    && lexically_normal(Path::new(argument)) == lexically_normal(path))
        }
    }
}

/// Whether any string in `value` contains `needle`, the request's declared
/// tools excepted (a tool's description could name a path; it is not
/// history).
fn history_contains(value: &Value, needle: &str) -> bool {
    fn walk(value: &Value, needle: &str) -> bool {
        match value {
            Value::String(text) => text.contains(needle),
            Value::Array(items) => items.iter().any(|item| walk(item, needle)),
            Value::Object(map) => map.values().any(|item| walk(item, needle)),
            _ => false,
        }
    }
    match value {
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| key.as_str() != "tools")
            .any(|(_, item)| walk(item, needle)),
        other => walk(other, needle),
    }
}

/// Whether the file at `path` is present in the request: read by a call in
/// `calls`, or loaded by the agent itself (its load marker in the history).
pub fn is_present(
    tool: &ReadToolForm,
    wire: ReadWire,
    calls: &[HistoryCall],
    payload: &Value,
    path: &Path,
) -> bool {
    if calls.iter().any(|call| call_reads(tool, wire.id_prefix(), call, path)) {
        return true;
    }
    tool.load_marker_for(&path.to_string_lossy())
        .is_some_and(|marker| history_contains(payload, &marker))
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

/// What one request's response gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadDecision {
    /// The request declares no tools: a side request, never edited.
    NoTools,
    /// No writer for this wire yet (part 2): relayed unchanged.
    WireNotImplemented(NoteWire),
    /// Nothing is due: every value is present, or its trigger has not fired.
    NothingDue,
    /// Something is due, but the request does not declare the mapped read
    /// tool with a schema the record fills: why.
    ToolNotDeclared(String),
    /// Something is due, but this response may not be replaced by tool
    /// calls: why.
    Suppressed(String),
    /// Inject reads of these values (indices into the spec's values), in
    /// order.
    Due(Vec<usize>),
}

/// Whether `schema` (the request's declaration of the read tool) takes the
/// record's call: it has the path argument and every other argument the
/// record fills, and requires nothing the record does not fill.
fn schema_takes_the_call(tool: &ReadToolForm, schema: Option<&Value>) -> Result<(), String> {
    let schema = schema.ok_or_else(|| format!("`{}` is declared with no schema", tool.name))?;
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("`{}`'s schema has no properties", tool.name))?;
    for argument in std::iter::once(&tool.path_argument).chain(tool.other_arguments.keys()) {
        if !properties.contains_key(argument) {
            return Err(format!("`{}`'s schema has no `{argument}`", tool.name));
        }
    }
    let required = schema.get("required").and_then(Value::as_array).into_iter().flatten();
    for name in required.filter_map(Value::as_str) {
        if name != tool.path_argument && !tool.other_arguments.contains_key(name) {
            return Err(format!(
                "`{}`'s schema requires `{name}`, which the capability record does not fill",
                tool.name
            ));
        }
    }
    Ok(())
}

/// Why the response to `payload` may not be replaced by tool calls, beyond
/// the reasons a note may not be added
/// ([`crate::notification_injection::suppression`]): tool choice `none`.
fn suppression(wire: ReadWire, payload: &Value) -> Option<String> {
    if let Some(why) = crate::notification_injection::suppression(wire.note_wire(), payload) {
        return Some(why);
    }
    let choice = payload.get("tool_choice");
    let none = match wire {
        ReadWire::AnthropicMessages => {
            choice.and_then(|choice| choice.get("type")).and_then(Value::as_str) == Some("none")
        }
        ReadWire::ChatCompletions => choice.and_then(Value::as_str) == Some("none"),
    };
    none.then(|| "the request's tool choice is none".to_string())
}

/// The decision for one request on `wire` whose JSON body is `payload`
/// (module documentation). A pure function: it reads the request alone.
pub fn decide(injection: &ReadInjection, wire: NoteWire, payload: &Value) -> ReadDecision {
    let Some(read_wire) = ReadWire::of(wire) else {
        return ReadDecision::WireNotImplemented(wire);
    };
    let catalog = crate::question_rewrite::tool_catalog(payload);
    if catalog.is_empty() {
        return ReadDecision::NoTools;
    }
    let calls = history_calls(read_wire, payload);
    let due: Vec<usize> = injection
        .values
        .iter()
        .enumerate()
        .filter(|(_, value)| match value.trigger {
            ReadTrigger::SessionStart => true,
            // Phase 2d's triggers, unknown to this proxy: never due.
            ReadTrigger::Unknown => false,
        })
        .filter(|(_, value)| !is_present(&injection.tool, read_wire, &calls, payload, &value.path))
        .map(|(index, _)| index)
        .collect();
    if due.is_empty() {
        return ReadDecision::NothingDue;
    }
    let declared = match catalog.get(&injection.tool.name) {
        Some(schema) => schema_takes_the_call(&injection.tool, schema.as_ref()),
        None => Err(format!(
            "the request does not declare `{}`",
            injection.tool.name
        )),
    };
    if let Err(why) = declared {
        return ReadDecision::ToolNotDeclared(why);
    }
    if let Some(why) = suppression(read_wire, payload) {
        return ReadDecision::Suppressed(why);
    }
    ReadDecision::Due(due)
}

/// The conversation a request belongs to under `rule`: the conversation
/// header's value, `/` and the sub-agent header's value when the request has
/// one; a body field's value; or `""` (the unnamed conversation) when the
/// rule names none or the request does not carry it.
pub fn conversation_key<H: RequestHeaders + ?Sized>(
    rule: &ConversationRule,
    headers: &H,
    payload: &Value,
) -> String {
    match rule {
        ConversationRule::Unnamed => String::new(),
        ConversationRule::Headers {
            conversation,
            subagent,
        } => {
            let mut key = headers.header(conversation).unwrap_or_default().to_string();
            if let Some(agent) = subagent.as_deref().and_then(|name| headers.header(name)) {
                key.push('/');
                key.push_str(agent);
            }
            key
        }
        ConversationRule::BodyField { pointer } => match payload.pointer(pointer) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// The latch
// ---------------------------------------------------------------------------

/// The files whose injection is in flight, per conversation: two concurrent
/// requests of one conversation never both inject one file (Proxy-Delivery.md
/// § Triggers).
#[derive(Debug, Default)]
pub struct ReadLatch {
    held: Mutex<HashSet<(String, PathBuf)>>,
}

impl ReadLatch {
    /// Claim each of `paths` in `conversation` that no other response holds;
    /// the guard names those it claimed and releases them when dropped.
    pub fn claim(
        self: &Arc<Self>,
        conversation: &str,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> LatchGuard {
        let mut held = self.held.lock().unwrap_or_else(|poison| poison.into_inner());
        let claimed = paths
            .into_iter()
            .filter(|path| held.insert((conversation.to_string(), path.clone())))
            .collect();
        LatchGuard {
            latch: Arc::clone(self),
            conversation: conversation.to_string(),
            paths: claimed,
        }
    }

    /// Whether `path` is held in `conversation`.
    pub fn holds(&self, conversation: &str, path: &Path) -> bool {
        self.held
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(&(conversation.to_string(), path.to_path_buf()))
    }
}

/// The files one response claimed in [`ReadLatch`]; released on drop.
#[derive(Debug)]
pub struct LatchGuard {
    latch: Arc<ReadLatch>,
    conversation: String,
    paths: Vec<PathBuf>,
}

impl LatchGuard {
    /// The files claimed.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }
}

impl Drop for LatchGuard {
    fn drop(&mut self) {
        let mut held = self.latch.held.lock().unwrap_or_else(|poison| poison.into_inner());
        for path in self.paths.drain(..) {
            held.remove(&(self.conversation.clone(), path));
        }
    }
}

// ---------------------------------------------------------------------------
// One request's plan and its response's stream
// ---------------------------------------------------------------------------

/// The report keys of every value of `injection`, for a session event.
fn value_keys(injection: &ReadInjection) -> String {
    injection
        .values
        .iter()
        .map(|value| value.key.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The report keys of `calls`, for a session event.
fn keys_of(calls: &[InjectedCall]) -> String {
    calls.iter().map(|call| call.key.as_str()).collect::<Vec<_>>().join(", ")
}

/// The read injection planned for one request's response: the calls to
/// inject and the latch they hold. Dropping it (the request was answered
/// without a provider response, by the monitor bootstrap or a refusal)
/// releases the latch, and the next trigger fires again.
#[derive(Debug)]
pub struct ReadInjectionPlan {
    stage: Arc<AgentConfigDelivery>,
    wire: ReadWire,
    conversation: String,
    calls: Vec<InjectedCall>,
    /// Held while the response is in flight, released when the plan (and
    /// the stream that owns it) is dropped.
    _latch: LatchGuard,
}

/// Plan the read injection of one request to `method` `target` with
/// `headers` and JSON body `payload`, for `stage`'s session: `None` when
/// nothing is injected into its response. Skips and failures that the spec
/// makes session events are sent here; the request itself is never changed.
pub fn plan<H: RequestHeaders + ?Sized>(
    stage: &Arc<AgentConfigDelivery>,
    method: &str,
    target: &str,
    headers: &H,
    payload: &Value,
) -> Option<ReadInjectionPlan> {
    let injection = stage.spec().read_injection.as_ref()?;
    let wire = inference_wire(method, target)?;
    let conversation = conversation_key(&injection.conversation, headers, payload);
    if let Some(read_wire) = ReadWire::of(wire) {
        report_errored_reads(stage, injection, read_wire, &conversation, payload);
    }
    let due = match decide(injection, wire, payload) {
        ReadDecision::Due(due) => due,
        ReadDecision::NoTools | ReadDecision::NothingDue => return None,
        ReadDecision::WireNotImplemented(wire) => {
            let key = format!("wire|{}", wire.as_str());
            stage.read_event_once(key, ReadEventLevel::MayNotReach, || {
                format!(
                    "{}: not injected: the proxy has no read-injection writer for {} yet \
                     (SAC-M16 phase 2c part 2)",
                    value_keys(injection),
                    wire.as_str()
                )
            });
            return None;
        }
        ReadDecision::ToolNotDeclared(why) => {
            let key = format!("tool|{conversation}");
            stage.read_event_once(key, ReadEventLevel::MayNotReach, || {
                format!(
                    "{}: not injected in conversation {conversation:?}: {why}; nothing reads it \
                     through the proxy in this conversation",
                    value_keys(injection)
                )
            });
            return None;
        }
        ReadDecision::Suppressed(why) => {
            let key = format!("suppressed|{conversation}|{why}");
            stage.read_event_once(key, ReadEventLevel::Info, || {
                format!(
                    "{}: not injected in conversation {conversation:?} on this response: {why}; \
                     the next trigger fires again",
                    value_keys(injection)
                )
            });
            return None;
        }
    };
    let read_wire = ReadWire::of(wire).expect("decide answered Due only on a written wire");
    let latch = stage.read_latch().claim(
        &conversation,
        due.iter().map(|&index| injection.values[index].path.clone()),
    );
    let calls: Vec<InjectedCall> = due
        .iter()
        .map(|&index| &injection.values[index])
        .filter(|value| latch.paths().contains(&value.path))
        .map(|value| {
            let path = value.path.to_string_lossy().into_owned();
            InjectedCall {
                id: format!("{}{}", read_wire.id_prefix(), uuid::Uuid::new_v4().simple()),
                tool: injection.tool.name.clone(),
                arguments: injection.tool.arguments(&path),
                path,
                key: value.key.clone(),
                trigger: value.trigger.describe(),
            }
        })
        .collect();
    if calls.is_empty() {
        // Every due file is being injected by a concurrent response.
        return None;
    }
    Some(ReadInjectionPlan {
        stage: Arc::clone(stage),
        wire: read_wire,
        conversation,
        calls,
        _latch: latch,
    })
}

/// A session event for each injected read the agent answered with an error,
/// once per call (Proxy-Delivery.md § Permissions: "the proxy records it,
/// sends a session event, and does not inject that file again in that
/// conversation"; the call stays in the history, so the file stays present).
fn report_errored_reads(
    stage: &Arc<AgentConfigDelivery>,
    injection: &ReadInjection,
    wire: ReadWire,
    conversation: &str,
    payload: &Value,
) {
    let errored = errored_injected_reads(wire, payload);
    if errored.is_empty() {
        return;
    }
    let calls = history_calls(wire, payload);
    for read in errored {
        let path = calls
            .iter()
            .find(|call| call.id.as_deref() == Some(read.id.as_str()))
            .and_then(|call| call.arguments.get(&injection.tool.path_argument))
            .and_then(Value::as_str)
            .unwrap_or("an unknown path")
            .to_string();
        stage.read_event_once(
            format!("errored|{}", read.id),
            ReadEventLevel::MayNotReach,
            || {
                format!(
                    "the injected read of {path} (call {}) came back as an error in conversation \
                 {conversation:?}: {:?}; it is not injected again in this conversation",
                    read.id, read.excerpt
                )
            },
        );
    }
}

impl ReadInjectionPlan {
    /// The calls the response is to carry.
    pub fn calls(&self) -> &[InjectedCall] {
        &self.calls
    }

    /// The conversation the plan is for.
    pub fn conversation(&self) -> &str {
        &self.conversation
    }

    /// The stream that edits the response, when its status and headers admit
    /// one: a success whose body is SSE or JSON without content coding.
    /// Otherwise the response is relayed as it is, nothing is injected, the
    /// latch is released and the outcome is a session event.
    pub fn for_response(
        self,
        status: u16,
        content_type: Option<&str>,
        content_encoding: Option<&str>,
    ) -> Option<ReadInjectionStream> {
        if !(200..300).contains(&status) {
            self.report(&EditOutcome::ProviderError(format!(
                "the provider answered HTTP {status}"
            )));
            return None;
        }
        if content_encoding.is_some_and(|coding| {
            let coding = coding.trim();
            !coding.is_empty() && !coding.eq_ignore_ascii_case("identity")
        }) {
            self.report(&EditOutcome::NotRecognised(format!(
                "its content coding {content_encoding:?} is not read"
            )));
            return None;
        }
        let content_type = content_type.unwrap_or_default().to_ascii_lowercase();
        let streaming = if content_type.contains("text/event-stream") {
            true
        } else if content_type.contains("json") {
            false
        } else {
            self.report(&EditOutcome::NotRecognised(format!(
                "its content type {content_type:?} is neither SSE nor JSON"
            )));
            return None;
        };
        let editor = ResponseEditor::new(self.wire, streaming, self.calls.clone());
        Some(ReadInjectionStream {
            plan: self,
            editor,
            reported: false,
        })
    }

    /// The session event of `outcome`.
    fn report(&self, outcome: &EditOutcome) {
        let calls = &self.calls;
        let conversation = &self.conversation;
        let message = match outcome {
            EditOutcome::Injected => calls
                .iter()
                .map(|call| {
                    format!(
                        "{}: read of {} injected on {} through `{}` in conversation \
                         {conversation:?} (call {})",
                        call.key, call.path, call.trigger, call.tool, call.id
                    )
                })
                .collect::<Vec<_>>()
                .join("; "),
            EditOutcome::Pending => format!(
                "{}: the response ended before its injection was decided (the agent went \
                 away); nothing injected in conversation {conversation:?}",
                keys_of(calls)
            ),
            EditOutcome::NotRecognised(why) => format!(
                "{}: response not recognised ({why}), relayed unchanged; nothing injected in \
                 conversation {conversation:?}, and the next trigger fires again",
                keys_of(calls)
            ),
            EditOutcome::ProviderError(why) => format!(
                "{}: {why}: relayed as it is; nothing injected in conversation \
                 {conversation:?}, and the next trigger fires again",
                keys_of(calls)
            ),
            EditOutcome::Cut => format!(
                "{}: the provider's response was cut before its end: relayed as it is; nothing \
                 injected in conversation {conversation:?}, and the next trigger fires again",
                keys_of(calls)
            ),
            EditOutcome::NotRecorded(why) => format!(
                "{}: not injected, relayed unchanged, because the injection could not be \
                 recorded: {why}",
                keys_of(calls)
            ),
        };
        // A ledger failure is a `warn`; every other outcome is an injection or
        // a skip whose value the conversation's next trigger delivers.
        let level = match outcome {
            EditOutcome::NotRecorded(_) => ReadEventLevel::MayNotReach,
            _ => ReadEventLevel::Info,
        };
        self.stage.read_event(level, message);
    }
}

/// A response being edited: the plan, and the writer
/// ([`writer::ResponseEditor`]) whose terminal step records the edit in the
/// session's ledger before the injected bytes are released.
#[derive(Debug)]
pub struct ReadInjectionStream {
    plan: ReadInjectionPlan,
    editor: ResponseEditor,
    reported: bool,
}

impl ReadInjectionStream {
    /// The agent-facing bytes for the next provider chunk.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let stage = &self.plan.stage;
        let conversation = self.plan.conversation.as_str();
        let out = self.editor.push(chunk, &mut |record: &EditRecord<'_>| {
            stage.record_read_injection(conversation, record)
        });
        self.report_when_decided();
        out
    }

    /// Everything still held once the provider's response ended.
    pub fn finish(&mut self) -> Vec<u8> {
        let stage = &self.plan.stage;
        let conversation = self.plan.conversation.as_str();
        let out = self.editor.finish(&mut |record: &EditRecord<'_>| {
            stage.record_read_injection(conversation, record)
        });
        self.report_when_decided();
        out
    }

    /// The provider's response failed before its end: everything held, as
    /// the provider sent it, and nothing injected.
    pub fn abandon(&mut self) -> Vec<u8> {
        let out = self.editor.abandon();
        self.report_when_decided();
        out
    }

    /// What became of the response so far.
    pub fn outcome(&self) -> &EditOutcome {
        self.editor.outcome()
    }

    /// Every byte the agent received, when the model's turn was replaced
    /// ([`ResponseEditor::delivered_when_injected`]); `None` otherwise. The
    /// exchange's expected tool events are read from these bytes: a withheld
    /// call never runs, and an injected one does.
    pub fn delivered_when_injected(&self) -> Option<&[u8]> {
        self.editor.delivered_when_injected()
    }

    fn report_when_decided(&mut self) {
        if self.reported || *self.editor.outcome() == EditOutcome::Pending {
            return;
        }
        self.reported = true;
        self.plan.report(self.editor.outcome());
    }
}

impl Drop for ReadInjectionStream {
    /// A response dropped before its injection was decided (the agent went
    /// away mid-stream) is a session event too; the latch is released with
    /// the plan.
    fn drop(&mut self) {
        if !self.reported {
            self.reported = true;
            self.plan.report(self.editor.outcome());
        }
    }
}

#[cfg(test)]
mod tests;
