// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario playback engine for deterministic testing
//!
//! This module implements the Scenario-Format.md specification for
//! deterministic playback of LLM interactions.
//!
//!
//! ## OVERVIEW:
//! The mock server simulates OpenAI/Anthropic API endpoints for deterministic testing.
//! It does NOT execute tools/processes itself - it only returns properly formatted API responses
//! that suggest tool usage. Tool execution happens separately in the agent client.
//!
//! The server is started with a specific TOOLS PROFILE (command-line option --tools-profile) that defines
//! the valid tool schemas for a particular coding agent (Codex, Claude, Gemini, etc.). This profile
//! determines how scenario events like agentEdits and agentToolUse are mapped to specific tool call
//! responses that are valid for that agent.
//!
//! TOOLS MAPPING PRINCIPLE: Scenario events represent a superset of all possible tools across all agents.
//! The tools profile provides mappings from scenario tool names to agent-specific tool implementations.
//! For example:
//! - Scenario `grep` → Claude: native `grep` tool → Other agents: `run_terminal_cmd` with `grep` command
//! - Scenario `read_file` → Claude: native `read_file` tool → Other agents: `run_terminal_cmd` with `cat` command
//!
//! TOOL CHANGES TRACKING: When tool validation fails in strict mode (--strict-tools-validation)
//! with FORCE_TOOLS_VALIDATION_FAILURE=1 set in the environment, the server automatically saves the
//! canonicalized tool definitions to agent-requests/{agent_name}/{version}/tools.json. This creates a
//! historical record of how third-party coding agents' tool definitions change over time, maintained in git.
//!
//! The FORCE_TOOLS_VALIDATION_FAILURE environment variable forces all tool validation to fail, ensuring that
//! real agent requests get captured even when their tools are normally considered valid.
//!
//! In strict tools validation mode (command-line option --strict-tools-validation), the server
//! immediately aborts if it encounters an unfamiliar tool definition, helping developers quickly
//! identify missing tool profiles and mappings during development.
//!
//! ## KEY PRINCIPLES:
//! 1. Session Isolation: Each unique API key represents a separate client session
//! 2. Timeline-Based Responses: Scenarios define deterministic sequences of agent behavior
//! 3. Protocol Compliance: Responses follow exact OpenAI/Anthropic API schemas with proper coalescing
//! 4. Provider-Specific Thinking: OpenAI keeps thinking internal (not in responses), Anthropic can expose thinking blocks
//! 5. Client Tool Validation: Server validates tool definitions sent by clients in API requests
//! 6. No Tool Execution: Server only suggests tool calls and edits, never executes them
//! 7. llmResponse Grouping: Multiple response elements can be grouped into single API responses
//! 8. Tool Evolution Tracking: Failed validations automatically save requests for historical tracking
//!
//! ## CONTENT-BASED SCENARIO MATCHING:
//!
//! The scenario player analyzes conversation history to find scenario events that match
//! the actual user inputs and tool results, then returns the appropriate following responses.
//! This allows agents to make extra requests without breaking the scenario flow.
//!
//! ```text
//! FOR each API request with conversation history:
//!     IF scenario not started:
//!         Check if request contains meaningful content, start scenario if so
//!
//!     Analyze last message in conversation history:
//!         IF role == "user": extract user input content, find matching userInputs event
//!                            in scenario, return the immediately following llmResponse.
//!         IF role == "tool": extract tool result content, find matching agentToolUse event
//!                            in scenario, return the immediately following llmResponse.
//!
//!     IF no matching scenario event found:
//!         Return minimal response (agent made unexpected request)
//! ```
//!
//! The test server processes timeline events in order, executing assertions
//! before returning the next response to verify that the expected outcomes
//! of previous responses have been met. This ensures filesystem state and
//! other conditions are validated immediately after tool execution, providing
//! deterministic testing of agent behavior and outcomes.
//!
//! ## COALESCING RULES:
//! - OpenAI: Thinking content is kept internal and NOT included in API responses. Only text content and tool_calls appear in the assistant message. Thinking is processed but remains hidden from the agent client.
//! - Anthropic: Thinking content can be exposed as separate "thinking" blocks in the response content array, alongside "text" blocks and "tool_use" blocks, all within a single API response.
//!
//! ## NOTE:
//! The mock server skips over events that don't generate API responses.
//! "llmResponse" groups, "think", "agentToolUse", "agentEdits", and "assistant" events produce API responses.
//! Other events are processed for test harness coordination but don't return data to the agent client.
//!
//! ## SESSION MANAGEMENT:
//! - API keys are arbitrary strings (any valid key works)
//! - Sessions persist across multiple API calls with same key
//! - Fresh API key = fresh scenario execution
//! - Enables concurrent testing without server restarts
//!
//! ## RESPONSE FORMATS:
//! - OpenAI: {"choices": [{"message": {"role": "assistant", "content": "text_content_only", "tool_calls": [...]}}]} - thinking is processed internally but NOT exposed in the response
//! - Anthropic: {"content": [{"type": "thinking", "thinking": "thinking_content"}, {"type": "text", "text": "text_content"}, {"type": "tool_use", ...}]} - thinking is exposed as separate content blocks
//!
//! ## TOOL CHANGES TRACKING:
//! When tool validation fails in strict mode, the request's tool definitions are
//! saved to: agent-requests/{agent_name}/{version}/tools.json
//!
//! The saved artifact is the CANONICALIZED tool definitions ONLY: the tools
//! array with each tool's name/description/schema kept, `cache_control`
//! decorations stripped, object keys recursively sorted, and tools sorted by
//! canonical capability name. The whole request envelope (system prompt,
//! messages, sampling params, beta/cache/metadata/stream) is discarded, so the
//! fixture is a pure function of the tool definitions. The file is (re)written
//! IFF the canonicalized tool definitions actually change — volatile
//! system-prompt/sampling/ordering churn never produces a diff.
//! Agent version is detected from the User-Agent header when available.
//!
//! This creates a git-tracked historical record of third-party agent tool
//! definitions:
//! - Captures the tool definitions agents send
//! - Enables updating tool profiles as agents change
//! - Provides evidence for tool mapping decisions
//! - Surfaces a diff exactly when a tool's name/description/schema changes
//!
//! This design enables deterministic, replayable testing of agent workflows with realistic LLM response patterns.
//!

pub mod question_tools;
pub mod tool_profiles;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

use serde_json::{Map as JsonMap, Value as JsonValue, json};
use serde_yaml;

use crate::{
    config::ProxyConfig,
    converters::ApiFormat,
    error::{Error, Result},
    proxy::{ProxyRequest, ProxyResponse},
    request_recorder::{CapturedRequest, RequestRecorder, WireProtocol},
};
use ah_scenario_format::{
    AgentEditsData, AssistantStep, ErrorData, FileEditSpec, ResponseElement, RoleConfig, Scenario,
    ScenarioLoader, ScenarioMatcher, ScenarioRecord, ScenarioSource, SymbolTable, ThinkingStep,
    TimelineEvent, TokenUsage, ToolResultData, ToolUseData, UserInputEntry,
    extract_prompt_from_input_content, extract_text_from_content_block, role_base_name,
    role_instance_captures, role_instance_name,
};

// Add missing dependencies for timeline processing
use chrono::Utc;
use uuid::Uuid;

/// `_meta` key for an empty response that splits adjacent tool actions only for
/// the listed agent families. Unmarked empty responses remain ordinary response
/// events for every agent.
const TOOL_ROUND_BOUNDARY_FOR_META_KEY: &str = "toolRoundBoundaryFor";

fn tool_round_boundary_agents(meta: Option<&serde_yaml::Value>) -> Option<&[serde_yaml::Value]> {
    meta?.get(TOOL_ROUND_BOUNDARY_FOR_META_KEY)?.as_sequence().map(Vec::as_slice)
}

fn is_conditional_tool_round_boundary(meta: Option<&serde_yaml::Value>) -> bool {
    meta.is_some_and(|meta| meta.get(TOOL_ROUND_BOUNDARY_FOR_META_KEY).is_some())
}

fn tool_round_boundary_applies_to(
    meta: Option<&serde_yaml::Value>,
    agent: tool_profiles::AgentSoftware,
) -> bool {
    let Some(agents) = tool_round_boundary_agents(meta) else {
        // Scenario validation rejects malformed declarations. Treat one as an
        // unconditional boundary here so direct unit construction fails closed.
        return true;
    };
    for name in agents {
        let Some(name) = name.as_str() else {
            return true;
        };
        let Some(listed) = tool_profiles::AgentSoftware::from_str_flexible(name) else {
            return true;
        };
        if listed == agent {
            return true;
        }
    }
    false
}

/// Per-session synchronization for a concurrent scenario role.
///
/// A parent request can otherwise race a child rollout after a spawn result:
/// some clients do not safely advance a parent tool turn while a child is
/// publishing its terminal result. The role terminal gate correlates the
/// parent boundary by stable tool-call ID and releases it only when the child
/// has reached a terminal model response. Interrupt scenarios can additionally
/// hold that terminal response until the parent executes `interrupt_agent`.
#[derive(Debug)]
pub struct RoleTerminalGate {
    child_terminal_ready: std::sync::atomic::AtomicBool,
    trigger_served: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
    terminal_notify: tokio::sync::Notify,
    notify: tokio::sync::Notify,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RoleTerminalGateState {
    child_terminal_ready: bool,
    trigger_served: bool,
    released: bool,
}

impl RoleTerminalGate {
    fn new() -> Self {
        Self {
            child_terminal_ready: std::sync::atomic::AtomicBool::new(false),
            trigger_served: std::sync::atomic::AtomicBool::new(false),
            released: std::sync::atomic::AtomicBool::new(false),
            terminal_notify: tokio::sync::Notify::new(),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Record progress from the child. A terminal, tool-free response opens the
    /// parent gate before an interrupt-held terminal response starts waiting.
    fn note_child_response(&self, contains_tool_call: bool) -> bool {
        use std::sync::atomic::Ordering;
        if contains_tool_call {
            return false;
        }
        if !self.child_terminal_ready.swap(true, Ordering::AcqRel) {
            self.terminal_notify.notify_waiters();
        }
        true
    }

    /// Wait until the child's ToolResult follow-up reaches its terminal
    /// response. A false return is an explicit scenario failure, not permission
    /// for the parent to continue without satisfying the causal boundary.
    async fn wait_for_terminal_ready(&self, timeout: std::time::Duration) -> bool {
        let notified = self.terminal_notify.notified();
        if self.child_terminal_ready.load(std::sync::atomic::Ordering::Acquire) {
            return true;
        }
        tokio::time::timeout(timeout, notified).await.is_ok()
    }

    /// Hold a child's response until its configured parent boundary or until
    /// `timeout` elapses. The `notified()` future is created before the flag
    /// re-check so a concurrent `notify_waiters()` cannot be lost.
    pub async fn hold_until_released(&self, timeout: std::time::Duration) -> Result<()> {
        let notified = self.notify.notified();
        if self.released.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        tokio::time::timeout(timeout, notified).await.map_err(|_| Error::Scenario {
            message: format!(
                "timed out waiting for the configured parent release boundary; gate state: {:?}",
                self.diagnostic_state()
            ),
        })?;
        Ok(())
    }

    /// Record a served response. The trigger turn marks the boundary; the
    /// following parent turn proves the manager tool has executed and releases
    /// the held child.
    fn note_parent_turn(&self, response: &ProxyResponse) {
        use std::sync::atomic::Ordering;
        if response_serves_manager_tool(response, "interrupt_agent") {
            self.trigger_served.store(true, Ordering::Release);
            return;
        }
        if self.trigger_served.load(Ordering::Acquire) {
            self.release();
        }
    }

    fn release(&self) {
        if !self.released.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }

    fn diagnostic_state(&self) -> RoleTerminalGateState {
        use std::sync::atomic::Ordering;
        RoleTerminalGateState {
            child_terminal_ready: self.child_terminal_ready.load(Ordering::Acquire),
            trigger_served: self.trigger_served.load(Ordering::Acquire),
            released: self.released.load(Ordering::Acquire),
        }
    }
}

/// A cloned parent-side wait handle that does not retain the scenario-player
/// lock while another role advances its cursor.
#[derive(Clone, Debug)]
pub struct ParentTerminalGateHandle {
    role_name: String,
    trigger_tool_use_id: String,
    gate: Arc<RoleTerminalGate>,
}

impl ParentTerminalGateHandle {
    /// Wait for the configured child role to reach its terminal response.
    pub async fn wait_for_terminal_ready(&self, timeout: std::time::Duration) -> Result<()> {
        if self.gate.wait_for_terminal_ready(timeout).await {
            return Ok(());
        }
        Err(Error::Scenario {
            message: format!(
                "timed out waiting for role {:?} to reach terminal after parent tool result {:?}; gate state: {:?}",
                self.role_name,
                self.trigger_tool_use_id,
                self.gate.diagnostic_state()
            ),
        })
    }
}

/// Whether a served [`ProxyResponse`] emits the named manager-tool call. Tool
/// catalogs occur only in requests, so matching a generated response is
/// sufficient for scenario synchronization.
fn response_serves_manager_tool(response: &ProxyResponse, tool_name: &str) -> bool {
    fn value_serves_tool(value: &JsonValue, tool_name: &str) -> bool {
        match value {
            JsonValue::Array(values) => {
                values.iter().any(|value| value_serves_tool(value, tool_name))
            }
            JsonValue::Object(object) => {
                let item_type = object.get("type").and_then(JsonValue::as_str);
                let direct_call = matches!(
                    item_type,
                    Some("function_call" | "custom_tool_call" | "local_shell_call" | "tool_use")
                ) && object.get("name").and_then(JsonValue::as_str)
                    == Some(tool_name);
                if direct_call {
                    return true;
                }
                if object.get("tool_calls").and_then(JsonValue::as_array).is_some_and(|calls| {
                    calls.iter().any(|call| {
                        call.get("name")
                            .or_else(|| {
                                call.get("function").and_then(|function| function.get("name"))
                            })
                            .and_then(JsonValue::as_str)
                            == Some(tool_name)
                    })
                }) {
                    return true;
                }
                object.values().any(|value| value_serves_tool(value, tool_name))
            }
            _ => false,
        }
    }

    value_serves_tool(&response.payload, tool_name)
        || response.sse_data.as_deref().is_some_and(|sse| {
            sse.lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim)
                .filter(|data| !data.is_empty() && *data != "[DONE]")
                .filter_map(|data| serde_json::from_str::<JsonValue>(data).ok())
                .any(|event| value_serves_tool(&event, tool_name))
        })
}

/// Whether a generated response asks the agent to execute a tool. A terminal
/// response is precisely a model response without one of these provider-native
/// tool-call shapes.
fn response_contains_tool_call(response: &ProxyResponse) -> bool {
    fn value_contains_tool_call(value: &JsonValue) -> bool {
        match value {
            JsonValue::Array(values) => values.iter().any(value_contains_tool_call),
            JsonValue::Object(object) => {
                if object.get("type").and_then(JsonValue::as_str).is_some_and(|kind| {
                    matches!(
                        kind,
                        "function_call"
                            | "custom_tool_call"
                            | "local_shell_call"
                            | "computer_call"
                            | "web_search_call"
                            | "file_search_call"
                            | "code_interpreter_call"
                            | "image_generation_call"
                            | "mcp_call"
                            | "tool_use"
                            | "server_tool_use"
                    )
                }) {
                    return true;
                }
                if object
                    .get("tool_calls")
                    .and_then(JsonValue::as_array)
                    .is_some_and(|calls| !calls.is_empty())
                    || object.get("function_call").is_some_and(|call| !call.is_null())
                {
                    return true;
                }
                object.values().any(value_contains_tool_call)
            }
            _ => false,
        }
    }

    if value_contains_tool_call(&response.payload) {
        return true;
    }

    response.sse_data.as_deref().is_some_and(|sse| {
        sse.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .filter(|data| !data.is_empty() && *data != "[DONE]")
            .filter_map(|data| serde_json::from_str::<JsonValue>(data).ok())
            .any(|event| value_contains_tool_call(&event))
    })
}

/// Extract stable tool-result IDs from supported provider request envelopes in
/// their request-history order.
///
/// The traversal is structural rather than transport-specific string matching:
/// Responses API call outputs, Chat Completions tool messages, Anthropic
/// `tool_result` blocks, and Gemini `functionResponse` objects all converge on
/// the same provider-neutral sequence used by role terminal barriers. Keeping
/// provider order is necessary because cumulative requests can contain results
/// for multiple child roles; the most recent result identifies the child the
/// parent is currently joining.
fn request_tool_result_ids_in_order(request: &ProxyRequest) -> Vec<String> {
    fn collect_result_object(value: &JsonValue, ids: &mut Vec<String>) {
        let Some(object) = value.as_object() else {
            return;
        };
        let item_type = object.get("type").and_then(JsonValue::as_str);
        if item_type.is_some_and(|kind| {
            matches!(
                kind,
                "function_call_output"
                    | "custom_tool_call_output"
                    | "local_shell_call_output"
                    | "computer_call_output"
            )
        }) {
            if let Some(id) =
                object.get("call_id").or_else(|| object.get("id")).and_then(JsonValue::as_str)
            {
                ids.push(id.to_string());
            }
        } else if item_type == Some("tool_result") {
            if let Some(id) = object.get("tool_use_id").and_then(JsonValue::as_str) {
                ids.push(id.to_string());
            }
        } else if object.get("role").and_then(JsonValue::as_str) == Some("tool") {
            if let Some(id) = object.get("tool_call_id").and_then(JsonValue::as_str) {
                ids.push(id.to_string());
            }
        }
        for key in ["functionResponse", "function_response"] {
            if let Some(response) = object.get(key).and_then(JsonValue::as_object) {
                if let Some(id) = response.get("id").and_then(JsonValue::as_str) {
                    ids.push(id.to_string());
                }
            }
        }
    }

    fn collect_conversation_item(value: &JsonValue, ids: &mut Vec<String>) {
        collect_result_object(value, ids);
        let Some(object) = value.as_object() else {
            return;
        };
        for key in ["content", "parts"] {
            if let Some(values) = object.get(key).and_then(JsonValue::as_array) {
                for value in values {
                    collect_result_object(value, ids);
                }
            }
        }
    }

    let mut ids = Vec::new();
    for key in ["input", "messages", "contents"] {
        if let Some(items) = request.payload.get(key).and_then(JsonValue::as_array) {
            for item in items {
                collect_conversation_item(item, &mut ids);
            }
        }
    }
    ids
}

#[cfg(test)]
fn request_tool_result_ids(request: &ProxyRequest) -> HashSet<String> {
    request_tool_result_ids_in_order(request).into_iter().collect()
}

/// Safety cap on an interrupt-held child response if its parent boundary is
/// never served.
pub const CHILD_RESPONSE_HOLD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RoleTerminalGateKey {
    scenario_name: String,
    session_id: String,
    role_name: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum RoleCacheIdentity {
    CodexThreadId(String),
    PromptCacheKey(String),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RoleCacheKey {
    session_id: String,
    identity: RoleCacheIdentity,
}

/// Scenario player for deterministic playback
pub struct ScenarioPlayer {
    config: Arc<RwLock<ProxyConfig>>,
    agent_requests_dir: Option<PathBuf>,
    pub scenarios: Vec<ScenarioRecord>,
    active_sessions: HashMap<String, ScenarioSession>,
    observed_declared_tools: HashMap<String, tool_profiles::DeclaredTools>,
    observed_declared_custom_tools: HashMap<String, HashSet<String>>,
    role_cache: HashMap<RoleCacheKey, String>,
    tool_profiles: Arc<tool_profiles::ToolProfiles>,
    role_terminal_gates: std::sync::Mutex<HashMap<RoleTerminalGateKey, Arc<RoleTerminalGate>>>,
    /// The `hold` of the response the last [`Self::play_request`] assembled.
    last_response_hold: Option<std::time::Duration>,
}

/// Extract the system prompt from an API request.
///
/// The system prompt appears differently depending on the API format:
/// - **Anthropic**: `payload.system` (string or array of content blocks)
/// - **OpenAI**: First message in `payload.messages` with `role: "system"`
fn extract_system_prompt_from_request(request: &ProxyRequest) -> Option<String> {
    let payload = &request.payload;

    // Anthropic format: "system" field at top level
    if let Some(system) = payload.get("system") {
        if let Some(text) = system.as_str() {
            return Some(text.to_string());
        }
        // Array of content blocks
        if let Some(parts) = system.as_array() {
            let mut texts = Vec::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                    texts.push(text.to_string());
                }
            }
            if !texts.is_empty() {
                return Some(texts.join("\n"));
            }
        }
    }

    // OpenAI format: first message with role "system"
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        for message in messages {
            if message.get("role").and_then(|r| r.as_str()) == Some("system") {
                if let Some(content) = message.get("content") {
                    return extract_text_from_content(content);
                }
            }
        }
    }

    if let Some(input_items) = payload.get("input").and_then(|v| v.as_array()) {
        for item in input_items {
            let Some(role) = openai_responses_message_role(item) else {
                continue;
            };
            if matches!(role, "system" | "developer" | "instruction") {
                if let Some(content) = item.get("content") {
                    return extract_text_from_content(content);
                }
            }
        }
    }

    None
}

/// Extract the concrete workspace AntiGravity reports in its live system prompt.
///
/// The REST executor can provision a worktree after the scenario proxy starts,
/// so the proxy's configured `workspace_root` is not authoritative for this
/// client. AntiGravity includes its active URI-to-corpus mapping in every model
/// request; use the URI side of that mapping and require an absolute local path.
fn antigravity_workspace_root_from_request(request: &ProxyRequest) -> Option<PathBuf> {
    const MAPPING_MARKER: &str =
        "The mapping is shown as follows in the format [URI] -> [CorpusName]:";

    let system_prompt = extract_system_prompt_from_request(request)?;
    let (_, mappings) = system_prompt.split_once(MAPPING_MARKER)?;
    let mut mapping_section_started = false;

    for line in mappings.lines() {
        let line = line.trim();
        if line.is_empty() {
            if mapping_section_started {
                break;
            }
            continue;
        }
        mapping_section_started = true;

        let Some((uri, _corpus_name)) = line.split_once(" -> ") else {
            break;
        };
        let workspace_root = PathBuf::from(uri.trim());
        if workspace_root.is_absolute() {
            return Some(workspace_root);
        }
    }

    None
}

fn extract_prompt_candidates_from_request(request: &ProxyRequest) -> Vec<String> {
    if let Some(prompt) = request.headers.get("x-scenario-prompt") {
        return vec![prompt.clone()];
    }
    extract_prompt_candidates_from_payload(&request.payload)
}

fn extract_prompt_candidates_from_payload(payload: &JsonValue) -> Vec<String> {
    if let Some(value) = payload.get("initialPrompt").and_then(|v| v.as_str()) {
        return vec![value.to_string()];
    }
    if let Some(value) = payload.get("prompt").and_then(|v| v.as_str()) {
        return vec![value.to_string()];
    }
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        let mut candidates = Vec::new();
        for message in messages.iter().rev() {
            if message.get("role").and_then(|role| role.as_str()) == Some("user") {
                if let Some(content) = message.get("content") {
                    for candidate in extract_prompt_candidates_from_content(content) {
                        push_unique_nonempty(&mut candidates, candidate);
                    }
                }
            }
        }
        if !candidates.is_empty() {
            return candidates;
        }
    }
    if let Some(input_items) = payload.get("input").and_then(|v| v.as_array()) {
        let mut candidates = Vec::new();
        for item in input_items.iter().rev() {
            let is_user_message = openai_responses_message_role(item) == Some("user");
            let is_agent_message =
                item.get("type").and_then(JsonValue::as_str) == Some("agent_message");
            if is_user_message || is_agent_message {
                if let Some(content) = item.get("content") {
                    for candidate in extract_prompt_candidates_from_content(content) {
                        push_unique_nonempty(&mut candidates, candidate);
                    }
                }
            }
        }
        if !candidates.is_empty() {
            return candidates;
        }
    }
    Vec::new()
}

fn openai_responses_message_role(item: &JsonValue) -> Option<&str> {
    let role = item.get("role").and_then(|role| role.as_str())?;
    match item.get("type").and_then(|item_type| item_type.as_str()) {
        None | Some("message") => Some(role),
        _ => None,
    }
}

/// Return the last conversational message, ignoring metadata-only system
/// messages appended after it.
///
/// Claude Code 2.1.207 started appending a `role: "system"` item containing
/// agent/skill metadata after the user message (and after later tool-result
/// messages). That item does not change which participant must speak next. The
/// scenario player therefore has to classify and extract from the last
/// non-system message instead of assuming `messages.last()` is conversational.
fn last_non_system_message(messages: &[JsonValue]) -> Option<&JsonValue> {
    messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(JsonValue::as_str) != Some("system"))
}

fn extract_text_from_content(content: &JsonValue) -> Option<String> {
    join_nonempty_text_parts(extract_text_parts_from_content(content))
}

fn extract_prompt_candidates_from_content(content: &JsonValue) -> Vec<String> {
    let parts = extract_text_parts_from_content(content);
    let mut candidates = Vec::new();
    for part in &parts {
        push_unique_nonempty(&mut candidates, part.clone());
    }
    if parts.len() > 1 {
        if let Some(joined) = join_nonempty_text_parts(parts) {
            push_unique_nonempty(&mut candidates, joined);
        }
    }
    candidates
}

fn join_nonempty_text_parts(parts: Vec<String>) -> Option<String> {
    let text = parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn push_unique_nonempty(candidates: &mut Vec<String>, value: String) {
    if value.trim().is_empty() || candidates.iter().any(|candidate| candidate == &value) {
        return;
    }
    candidates.push(value);
}

fn spawn_agent_id_from_request(request: &ProxyRequest, spawn_call_id: &str) -> Option<String> {
    let items = request
        .payload
        .get("input")
        .and_then(|items| items.as_array())
        .or_else(|| request.payload.get("messages").and_then(|items| items.as_array()))?;

    for item in items.iter().rev() {
        let call_id = item
            .get("call_id")
            .or_else(|| item.get("tool_call_id"))
            .and_then(|value| value.as_str());
        if call_id != Some(spawn_call_id) {
            continue;
        }

        if let Some(agent_id) = item
            .get("output")
            .or_else(|| item.get("content"))
            .and_then(spawn_agent_id_from_output)
        {
            return Some(agent_id);
        }
    }

    None
}

fn spawn_agent_id_from_output(output: &JsonValue) -> Option<String> {
    match output {
        JsonValue::Object(object) => object
            .get("agent_id")
            .or_else(|| object.get("id"))
            .or_else(|| object.get("task_name"))
            .and_then(|value| value.as_str())
            .map(str::to_string),
        JsonValue::String(text) => serde_json::from_str::<JsonValue>(text)
            .ok()
            .and_then(|value| spawn_agent_id_from_output(&value)),
        JsonValue::Array(items) => items.iter().find_map(spawn_agent_id_from_output),
        _ => None,
    }
}

fn extract_text_parts_from_content(content: &JsonValue) -> Vec<String> {
    if let Some(text) = content.as_str() {
        return vec![text.to_string()];
    }
    if let Some(parts) = content.as_array() {
        let mut texts = Vec::new();
        for part in parts {
            if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                texts.push(text.to_string());
                continue;
            }
            if let Some(text) = part.get("encrypted_content").and_then(|t| t.as_str()) {
                texts.push(text.to_string());
                continue;
            }
            if let Some(value) = part.get("content").and_then(|t| t.as_str()) {
                texts.push(value.to_string());
            }
        }
        return texts;
    }
    Vec::new()
}

fn last_anthropic_tool_result_block(message: &JsonValue) -> Option<&JsonValue> {
    message.get("content").and_then(|content| content.as_array()).and_then(|parts| {
        parts
            .iter()
            .rev()
            .find(|part| part.get("type").and_then(|value| value.as_str()) == Some("tool_result"))
    })
}

fn user_input_text_matches(actual: &str, expected: &str) -> bool {
    if expected.trim().is_empty() {
        return false;
    }
    if actual.contains(expected) {
        return true;
    }

    let normalized_actual = normalize_user_input_text(actual);
    let normalized_expected = normalize_user_input_text(expected);
    !normalized_expected.is_empty() && normalized_actual.contains(&normalized_expected)
}

fn normalize_user_input_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The API key a request arrived with: the bearer token of `authorization`,
/// else the `api-key` header, else `x-api-key` (Anthropic). The scenario
/// player keys its sessions by it.
fn request_api_key(request: &ProxyRequest) -> Option<&str> {
    if let Some(bearer_token) = request
        .headers
        .get("authorization")
        .and_then(|auth| auth.strip_prefix("Bearer "))
    {
        return Some(bearer_token);
    }
    request
        .headers
        .get("api-key")
        .or_else(|| request.headers.get("x-api-key"))
        .map(String::as_str)
}

/// The lowercase hex SHA-256 of the request's API key, `None` when it carried
/// none: what the request log records so a test can tell WHICH credential
/// reached the provider without the log holding another copy of it
/// (Scenario-Format.md "Test Server Request Log").
fn request_api_key_sha256(request: &ProxyRequest) -> Option<String> {
    use sha2::Digest as _;
    request_api_key(request).map(|key| hex::encode(sha2::Sha256::digest(key.as_bytes())))
}

/// The digest of the conversation a request carries (whether it streams, its
/// `system`, and its `messages` or Responses `input`): equal for a request a
/// client sent again.
fn request_conversation_digest(request: &ProxyRequest) -> String {
    use sha2::Digest as _;
    let conversation = json!({
        // A streamed and an unstreamed request are answered in different
        // shapes, so they are never each other's retry.
        "streaming": request.streaming,
        "system": request.payload.get("system"),
        "messages": request.payload.get("messages"),
        "input": request.payload.get("input"),
    });
    hex::encode(sha2::Sha256::digest(conversation.to_string().as_bytes()))
}

/// Opening of the placeholder that lifts a value OUT of the live prompt.
const PROMPT_BETWEEN_PREFIX: &str = "${prompt_between:";

/// Substitute every `${prompt_between:AFTER|BEFORE}` in `text` with the slice
/// of the live prompt that sits between those two literals.
///
/// A scenario cannot spell out every value a response has to carry, because
/// some of them are chosen by the CALLER at run time: an orchestration loop
/// tells the agent to write its report at a per-round path inside a temporary
/// workspace, and only the prompt knows what that path is. Without this, such a
/// step can only be scripted by mocking the agent — which is precisely what a
/// provider-level mock exists to avoid.
///
/// Literal delimiters rather than a regex: the anchor is then the prompt's own
/// words (`Write \`…\`:`), which is both readable in the scenario and self-
/// checking against a prompt that changed.
///
/// A placeholder the prompt does not satisfy is an ERROR rather than an empty
/// substitution. The alternative is a file written somewhere the caller is not
/// looking, and a caller that then reports a missing artifact with no clue why.
///
/// The haystacks are the system prompt, then the user prompts, then — last, so
/// no existing capture can change which text it is read from — every
/// `role: "system"` entry of `messages`. Claude Code moved its environment
/// section ("Primary working directory: …") out of the top-level `system` into
/// such an entry, and that section is the only place a scenario can learn where
/// a session whose workspace was provisioned after the mock started (a
/// worktree, an isolated copy) is actually running.
fn resolve_prompt_between(text: &str, request: Option<&ProxyRequest>) -> Result<String> {
    let mut haystacks: Vec<String> = Vec::new();
    if let Some(request) = request {
        if let Some(system) = extract_system_prompt_from_request(request) {
            haystacks.push(system);
        }
        haystacks.extend(extract_prompt_candidates_from_request(request));
        haystacks.extend(system_role_message_texts(request));
    }
    resolve_prompt_between_in(text, &haystacks)
}

/// The text of every `role: "system"` entry in an Anthropic- or Chat-style
/// `messages` array, in order.
fn system_role_message_texts(request: &ProxyRequest) -> Vec<String> {
    request
        .payload
        .get("messages")
        .and_then(|messages| messages.as_array())
        .into_iter()
        .flatten()
        .filter(|message| message.get("role").and_then(|role| role.as_str()) == Some("system"))
        .filter_map(|message| message.get("content").and_then(extract_text_from_content))
        .collect()
}

/// [`resolve_prompt_between`] against prompts that did not arrive as an LLM
/// request.
///
/// Amp does its inference server-side and never sends one, so its prompt
/// reaches the mock as a thread-socket message instead — but the scenario
/// language it is written in is the same language, and there must be exactly
/// one definition of it. `amp-poc-backend` calls this through a
/// `PromptResolver` callback so it needs no dependency on this crate.
pub fn resolve_prompt_between_in(text: &str, haystacks: &[String]) -> Result<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(PROMPT_BETWEEN_PREFIX) {
        out.push_str(&rest[..start]);
        let body_start = start + PROMPT_BETWEEN_PREFIX.len();
        let body_end =
            rest[body_start..].find('}').map(|idx| body_start + idx).ok_or_else(|| {
                Error::ScenarioAuthoring {
                    message: format!(
                        "unterminated `{PROMPT_BETWEEN_PREFIX}…}}` placeholder in {rest}"
                    ),
                }
            })?;
        let body = &rest[body_start..body_end];
        let (after, before) = body.split_once('|').ok_or_else(|| Error::ScenarioAuthoring {
            message: format!(
                "`{PROMPT_BETWEEN_PREFIX}{body}}}` needs two literals separated by `|`"
            ),
        })?;

        let captured = haystacks
            .iter()
            .find_map(|haystack| slice_between(haystack, after, before))
            .ok_or_else(|| Error::ScenarioAuthoring {
                message: format!(
                    "scenario captures the text between {after:?} and {before:?}, which this \
                     request's prompt does not contain"
                ),
            })?;
        out.push_str(&captured);
        rest = &rest[body_end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The first slice of `haystack` delimited by `after` and `before`.
fn slice_between(haystack: &str, after: &str, before: &str) -> Option<String> {
    let start = haystack.find(after)? + after.len();
    let tail = &haystack[start..];
    let end = tail.find(before)?;
    Some(tail[..end].to_string())
}

// ── Runtime placeholders: `${capture:NAME}` and `${var:NAME}` ───────────────
//
// Scenario-Format.md "Runtime Placeholders". Both name a value that does not
// exist when the scenario is written and may not exist yet when the response
// that uses it is first asked for: a tool's answer (the request that carries
// it has not arrived) or a value the TEST writes once it learns it. Unlike a
// `${prompt_between:…}` that the prompt does not satisfy, such a value is
// PENDING rather than wrong, so it is reported as `Error::ScenarioPending` and
// answered with a retryable error by `ScenarioSession::process_request`, which
// also keeps the scenario cursor where it was.

/// Opening of the placeholder that reads a value a `capture` took from a tool
/// result.
const CAPTURE_PREFIX: &str = "${capture:";
/// Opening of the placeholder that reads the test server's variables file.
const VAR_PREFIX: &str = "${var:";
/// The suffix that writes a value escaped as the inside of a JSON string.
const JSON_FILTER: &str = "|json";

/// One `capture` entry a scenario declares: which tool call's result it reads
/// and what it looks for there.
#[derive(Debug, Clone)]
pub(crate) struct CaptureSpec {
    call_id: String,
    pattern: regex::Regex,
}

/// Every `capture` the scenario's timeline declares, by name.
///
/// The loader already refused a scenario whose capture has no `toolCallId`, a
/// malformed name, a duplicate name or a regex that does not compile; this is
/// the compiled form the playback reads. A failure here can only mean the
/// scenario reached the player without going through the loader, so it is an
/// authoring error, not a panic.
fn collect_capture_specs(scenario: &Scenario) -> Result<HashMap<String, CaptureSpec>> {
    let mut specs = HashMap::new();
    let mut visit = |tool: &ToolUseData| -> Result<()> {
        let Some(capture) = &tool.capture else {
            return Ok(());
        };
        let call_id = tool.tool_call_id.clone().ok_or_else(|| Error::ScenarioAuthoring {
            message: format!(
                "agentToolUse {:?} declares `capture` without a `toolCallId`",
                tool.tool_name
            ),
        })?;
        for (name, pattern) in capture.iter() {
            let pattern = regex::Regex::new(pattern).map_err(|error| Error::ScenarioAuthoring {
                message: format!("capture {name:?} has an invalid regex {pattern:?}: {error}"),
            })?;
            let spec = CaptureSpec {
                call_id: call_id.clone(),
                pattern,
            };
            if specs.insert(name.clone(), spec).is_some() {
                return Err(Error::ScenarioAuthoring {
                    message: format!("capture {name:?} is declared twice"),
                });
            }
        }
        Ok(())
    };
    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::AgentToolUse { agent_tool_use, .. } => visit(agent_tool_use)?,
            TimelineEvent::LlmResponse { llm_response, .. } => {
                for element in llm_response {
                    if let ResponseElement::AgentToolUse { agent_tool_use } = element {
                        visit(agent_tool_use)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(specs)
}

/// The text of the result the live request carries for the tool call
/// `call_id`, in whichever wire shape the client speaks, or `None` when the
/// request carries no result for it.
///
/// - Anthropic Messages: a `tool_result` block with that `tool_use_id`, whose
///   `content` is a string or a list of `text` blocks (joined by newlines).
/// - OpenAI Chat Completions: a `role: "tool"` message with that
///   `tool_call_id`.
/// - OpenAI Responses: a `*_call_output` item with that `call_id`.
///
/// A structured result (an object, or a block that is not text) is read as
/// its JSON text, so a capture still sees every value it holds.
fn tool_result_text_for_call(request: &ProxyRequest, call_id: &str) -> Option<String> {
    fn text_of(content: &JsonValue) -> String {
        match content {
            JsonValue::String(text) => text.clone(),
            JsonValue::Array(blocks) => blocks
                .iter()
                .map(
                    |block| match block.get("text").and_then(JsonValue::as_str) {
                        Some(text) => text.to_string(),
                        None => {
                            block.as_str().map(str::to_string).unwrap_or_else(|| block.to_string())
                        }
                    },
                )
                .collect::<Vec<_>>()
                .join("\n"),
            JsonValue::Null => String::new(),
            other => other.to_string(),
        }
    }
    let mut found = None;
    if let Some(messages) = request.payload.get("messages").and_then(JsonValue::as_array) {
        for message in messages {
            if message.get("tool_call_id").and_then(JsonValue::as_str) == Some(call_id) {
                found = Some(text_of(message.get("content").unwrap_or(&JsonValue::Null)));
            }
            for block in message.get("content").and_then(JsonValue::as_array).into_iter().flatten()
            {
                if block.get("type").and_then(JsonValue::as_str) == Some("tool_result")
                    && block.get("tool_use_id").and_then(JsonValue::as_str) == Some(call_id)
                {
                    found = Some(text_of(block.get("content").unwrap_or(&JsonValue::Null)));
                }
            }
        }
    }
    if let Some(items) = request.payload.get("input").and_then(JsonValue::as_array) {
        for item in items {
            let is_output = item
                .get("type")
                .and_then(JsonValue::as_str)
                .is_some_and(|kind| kind.ends_with("_call_output"));
            if is_output && item.get("call_id").and_then(JsonValue::as_str) == Some(call_id) {
                found = Some(text_of(item.get("output").unwrap_or(&JsonValue::Null)));
            }
        }
    }
    found
}

/// The value of `name` in the variables file, `Ok(None)` when the file (or
/// the name in it) is not there yet.
///
/// A file that exists but is not one JSON object of strings and numbers is an
/// authoring error: the spec asks the test to replace the file atomically, so
/// a half-written file is a test bug worth naming rather than a value to wait
/// for.
fn scenario_variable(path: &std::path::Path, name: &str) -> Result<Option<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::ScenarioAuthoring {
                message: format!(
                    "cannot read the scenario variables file {}: {error}",
                    path.display()
                ),
            });
        }
    };
    let JsonValue::Object(values) =
        serde_json::from_str::<JsonValue>(&text).map_err(|error| Error::ScenarioAuthoring {
            message: format!(
                "the scenario variables file {} is not JSON: {error}",
                path.display()
            ),
        })?
    else {
        return Err(Error::ScenarioAuthoring {
            message: format!(
                "the scenario variables file {} is not one JSON object",
                path.display()
            ),
        });
    };
    match values.get(name) {
        None => Ok(None),
        Some(JsonValue::String(value)) => Ok(Some(value.clone())),
        Some(JsonValue::Number(value)) => Ok(Some(value.to_string())),
        Some(other) => Err(Error::ScenarioAuthoring {
            message: format!(
                "scenario variable {name:?} in {} is {other}, not a string or a number",
                path.display()
            ),
        }),
    }
}

/// `value` escaped as the inside of a JSON string literal, without the quotes.
fn json_string_body(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted[1..quoted.len() - 1].to_string()
}

/// Substitute every `${capture:NAME}` and `${var:NAME}` (each optionally with
/// `|json`) and every `${prompt_between:AFTER|BEFORE}` in `text`, in one pass.
/// See the section comment above for which failures are pending and which are
/// authoring errors.
fn resolve_runtime_placeholders(
    text: &str,
    request: Option<&ProxyRequest>,
    captures: &HashMap<String, CaptureSpec>,
    vars_file: Option<&std::path::Path>,
) -> Result<String> {
    if ![CAPTURE_PREFIX, VAR_PREFIX, PROMPT_BETWEEN_PREFIX]
        .iter()
        .any(|prefix| text.contains(prefix))
    {
        return Ok(text.to_string());
    }
    let mut out = String::new();
    let mut rest = text;
    loop {
        let next = [CAPTURE_PREFIX, VAR_PREFIX, PROMPT_BETWEEN_PREFIX]
            .into_iter()
            .filter_map(|prefix| rest.find(prefix).map(|at| (at, prefix)))
            .min_by_key(|(at, _)| *at);
        let Some((start, prefix)) = next else {
            break;
        };
        out.push_str(&rest[..start]);
        let body_start = start + prefix.len();
        let body_end = rest[body_start..].find('}').map(|at| body_start + at).ok_or_else(|| {
            Error::ScenarioAuthoring {
                message: format!("unterminated `{prefix}…}}` placeholder in {text}"),
            }
        })?;
        let body = &rest[body_start..body_end];
        if prefix == PROMPT_BETWEEN_PREFIX {
            // Resolved here, in the same single pass, rather than before or
            // after: a value one kind of placeholder inserts (a tool's answer,
            // a prompt the caller wrote) is then never read as a placeholder
            // of another kind.
            out.push_str(&resolve_prompt_between(&rest[start..=body_end], request)?);
            rest = &rest[body_end + 1..];
            continue;
        }
        let (name, json) = match body.strip_suffix(JSON_FILTER) {
            Some(name) => (name, true),
            None => (body, false),
        };
        if !ah_scenario_format::is_capture_name(name) {
            return Err(Error::ScenarioAuthoring {
                message: format!(
                    "`{prefix}{body}}}` does not name a value (expected NAME or NAME|json)"
                ),
            });
        }
        let value = if prefix == CAPTURE_PREFIX {
            let spec = captures.get(name).ok_or_else(|| Error::ScenarioAuthoring {
                message: format!(
                    "`${{capture:{name}}}` names no `capture` the scenario declares; declared: {:?}",
                    {
                        let mut names = captures.keys().collect::<Vec<_>>();
                        names.sort();
                        names
                    }
                ),
            })?;
            let result =
                request.and_then(|request| tool_result_text_for_call(request, &spec.call_id));
            let Some(result) = result else {
                return Err(Error::ScenarioPending {
                    message: format!(
                        "`${{capture:{name}}}` waits for the result of tool call {:?}, which this \
                         request does not carry yet",
                        spec.call_id
                    ),
                });
            };
            let captured = spec.pattern.captures(&result).map(|found| {
                found
                    .get(1)
                    .or_else(|| found.get(0))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default()
            });
            captured.ok_or_else(|| Error::ScenarioPending {
                message: format!(
                    "`${{capture:{name}}}`: the result of tool call {:?} does not match {:?}",
                    spec.call_id,
                    spec.pattern.as_str()
                ),
            })?
        } else {
            let path = vars_file.ok_or_else(|| Error::ScenarioAuthoring {
                message: format!(
                    "`${{var:{name}}}` needs a variables file, and the test server was started \
                     without --scenario-vars"
                ),
            })?;
            scenario_variable(path, name)?.ok_or_else(|| Error::ScenarioPending {
                message: format!(
                    "`${{var:{name}}}` is not in the scenario variables file {} yet",
                    path.display()
                ),
            })?
        };
        out.push_str(&if json {
            json_string_body(&value)
        } else {
            value
        });
        rest = &rest[body_end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Per-tool decoration fields that are volatile / provider bookkeeping and are
/// NOT part of a tool's material definition. Stripped (recursively) before a
/// tool is serialized into a fixture so caching hints never cause churn.
const STRIPPED_TOOL_FIELDS: &[&str] = &["cache_control"];

/// Recursively rewrite a JSON value into a canonical form:
/// - object keys sorted (a `serde_json::Map` with the `preserve_order` feature
///   keeps insertion order, so we rebuild it deterministically);
/// - `cache_control` (and any other [`STRIPPED_TOOL_FIELDS`]) decorations
///   removed at every level;
/// - arrays canonicalized element-wise but order preserved (a tool's schema —
///   `required`, `enum`, `oneOf`, … — is order-significant).
fn canonicalize_json_value(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(map) => {
            let mut entries: Vec<(&String, &JsonValue)> = map
                .iter()
                .filter(|(k, _)| !STRIPPED_TOOL_FIELDS.contains(&k.as_str()))
                .collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            let mut out = JsonMap::new();
            for (k, v) in entries {
                out.insert(k.clone(), canonicalize_json_value(v));
            }
            JsonValue::Object(out)
        }
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(canonicalize_json_value).collect())
        }
        other => other.clone(),
    }
}

/// Return the tool catalog declared by an agent request.
///
/// Most HTTP clients put `tools` at the request root. Codex WebSocket clients
/// starting with 0.144 send the catalog once in their `generate: false` warmup,
/// nested on a developer input item, and omit it from subsequent turns on the
/// same connection. Treat both representations as the same declaration so
/// validation and fixture capture do not depend on the transport optimization.
pub fn declared_tool_definitions(request_body: &JsonValue) -> Option<&Vec<JsonValue>> {
    request_body.get("tools").and_then(JsonValue::as_array).or_else(|| {
        request_body.get("input").and_then(JsonValue::as_array).and_then(|input| {
            input.iter().find_map(|item| item.get("tools").and_then(JsonValue::as_array))
        })
    })
}

/// The model the Muse catalog serves when the scenario declares none: the
/// invented id of the M1 fixture `agent-requests/muse/1.4.8/models.json`.
pub const MUSE_DEFAULT_SCENARIO_MODEL: &str = "muse-test";

/// The `release_date` of the default catalog row. Any date works; a row
/// without one is not eligible as Muse's default model.
const MUSE_CATALOG_RELEASE_DATE: &str = "2026-01-01";

/// The body of Muse Code's `GET /muse-code/models` for a scenario's models.
///
/// `models` are `(model id, display name)` pairs, the default first; an empty
/// list serves [`MUSE_DEFAULT_SCENARIO_MODEL`]. The shape is the one Muse 1.4.8
/// accepts (specs/3rd-Party-Agents/Muse.md, "Provider wire shape"): an
/// OpenAI-style model list whose rows are visible only with an object under
/// `metadata["muse-code"]`, where `name` is the display label. Only the first
/// row carries a `release_date`, so it is the one Muse picks when no
/// `--model` is given; the others stay selectable.
pub fn muse_model_catalog(models: &[(String, Option<String>)]) -> JsonValue {
    let default = [(MUSE_DEFAULT_SCENARIO_MODEL.to_string(), None)];
    let models = if models.is_empty() {
        &default[..]
    } else {
        models
    };
    let rows: Vec<JsonValue> = models
        .iter()
        .enumerate()
        .map(|(index, (id, name))| {
            let mut muse_code = serde_json::json!({ "name": name.as_deref().unwrap_or(id) });
            if index == 0 {
                muse_code["release_date"] = JsonValue::from(MUSE_CATALOG_RELEASE_DATE);
            }
            serde_json::json!({
                "id": id,
                "object": "model",
                "created": 0,
                "owned_by": "meta",
                "metadata": { "muse-code": muse_code },
            })
        })
        .collect();
    serde_json::json!({ "object": "list", "data": rows })
}

/// The one tool a Muse reminder child declares (see [`muse_reminder_decision_args`]).
pub const MUSE_REMINDER_DECISION_TOOL: &str = "submit_reminder_decision";

/// What a reminder child's `reason` says when the mock declines to remind.
const MUSE_REMINDER_NONE_REASON: &str = "No reminder needed.";

/// The arguments of a `decision: "none"` answer to a Muse reminder child, or
/// `None` when `request_body` is not a reminder child's request.
///
/// Muse 1.4.8 runs reminder observers (`skill-reminder`, `goal-reminder`,
/// `verify-reminder`) beside the main agent. Under `serve` they cannot be
/// switched off (it has no `--disable-reminders`), and each sends its own
/// `POST /v1/responses` (header `x-tbh-agent-role: reminder:<name>`) whose only
/// tool is `submit_reminder_decision` inside the `muse` namespace. A reply that
/// does not call it is retried, so a scenario that never scripted these calls
/// would see them consume its turns. Verified against the real binary in M2
/// (specs/3rd-Party-Agents/Muse.md, "Extra model calls under `serve`").
///
/// The request is recognized by that tool surface alone — exactly one callable
/// tool, named `submit_reminder_decision` — never by the header, so the
/// decision is the same whichever transport forwarded it. The arguments are
/// built from the declared schema, because each reminder declares a different
/// required set: `decision` is `"none"`, `reason` (and any other required
/// string that is not nullable) gets a short fixed text, and every other
/// required member is `null`, which each declaration admits.
pub fn muse_reminder_decision_args(
    request_body: &JsonValue,
) -> Option<HashMap<String, serde_yaml::Value>> {
    fn callable<'a>(entry: &'a JsonValue, out: &mut Vec<&'a JsonValue>) {
        if entry.get("type").and_then(JsonValue::as_str) == Some("namespace") {
            for child in entry.get("tools").and_then(JsonValue::as_array).into_iter().flatten() {
                callable(child, out);
            }
        } else {
            out.push(entry);
        }
    }

    let mut tools = Vec::new();
    for entry in declared_tool_definitions(request_body)? {
        callable(entry, &mut tools);
    }
    let [tool] = tools.as_slice() else {
        return None;
    };
    if tool.get("name").and_then(JsonValue::as_str) != Some(MUSE_REMINDER_DECISION_TOOL) {
        return None;
    }

    let parameters = tool.get("parameters");
    let properties = parameters.and_then(|p| p.get("properties"));
    let required = parameters
        .and_then(|p| p.get("required"))
        .and_then(JsonValue::as_array)
        .map(|names| names.iter().filter_map(JsonValue::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    // Whether the member's declared `type` admits `kind`; an untyped member
    // admits anything.
    let admits = |name: &str, kind: &str| match properties
        .and_then(|p| p.get(name))
        .and_then(|schema| schema.get("type"))
    {
        Some(JsonValue::Array(types)) => types.iter().any(|t| t == kind),
        Some(single) => single == kind,
        None => true,
    };

    let mut args = HashMap::from([(
        "decision".to_string(),
        serde_yaml::Value::String("none".to_string()),
    )]);
    for name in required.into_iter().filter(|name| *name != "decision") {
        let text = admits(name, "string") && (name == "reason" || !admits(name, "null"));
        let value = if text {
            serde_yaml::Value::String(MUSE_REMINDER_NONE_REASON.to_string())
        } else {
            serde_yaml::Value::Null
        };
        args.insert(name.to_string(), value);
    }
    Some(args)
}

fn declared_custom_tool_names(request_body: &JsonValue) -> HashSet<String> {
    fn collect(entry: &JsonValue, names: &mut HashSet<String>) {
        if entry.get("type").and_then(JsonValue::as_str) == Some("namespace") {
            if let Some(children) = entry.get("tools").and_then(JsonValue::as_array) {
                for child in children {
                    collect(child, names);
                }
            }
            return;
        }
        if entry.get("type").and_then(JsonValue::as_str) == Some("custom") {
            if let Some(name) = tool_profiles::DeclaredTools::tool_entry_name(entry) {
                names.insert(name.to_string());
            }
        }
    }

    let mut names = HashSet::new();
    if let Some(tools) = declared_tool_definitions(request_body) {
        for tool in tools {
            collect(tool, &mut names);
        }
    }
    names
}

/// Extract and canonicalize the *tool definitions* from a captured request
/// body — the sole material content of an agent-request fixture.
///
/// The request envelope (`system` prompt, `messages`, sampling params,
/// `anthropic_beta`, `metadata`, `stream`, …) is discarded entirely; only the
/// declared tool array survives, keeping each tool's name + description +
/// schema (`input_schema`/`parameters`). Each tool is canonicalized
/// ([`canonicalize_json_value`]: keys sorted, `cache_control` stripped) and the
/// tools are sorted by [`ToolProfiles::canonical_capability_name`] so alias
/// renames (`exec_command` ↔ `shell_command`, `Bash` ↔ `PowerShell`) do not
/// reorder the fixture.
///
/// Returns `None` when the request declares no tools (nothing worth recording).
pub fn canonical_tool_definitions(request_body: &JsonValue) -> Option<JsonValue> {
    use crate::scenario::tool_profiles::{DeclaredTools, ToolProfiles};

    let tools = declared_tool_definitions(request_body)?;
    if tools.is_empty() {
        return None;
    }

    let mut canonical: Vec<(String, JsonValue)> = tools
        .iter()
        .map(|tool| {
            // Sort key: canonical capability name (falls back to the raw name,
            // then to empty for nameless entries) so alias renames stay put.
            let name = DeclaredTools::tool_entry_name(tool).unwrap_or("");
            let sort_key = ToolProfiles::canonical_capability_name(name).to_string();
            (sort_key, canonicalize_json_value(tool))
        })
        .collect();

    // Stable sort by canonical name; ties keep declared order deterministically.
    canonical.sort_by(|(a, _), (b, _)| a.cmp(b));

    Some(JsonValue::Array(
        canonical.into_iter().map(|(_, v)| v).collect(),
    ))
}

/// Write the canonicalized tool definitions of `request_body` to `request_file`,
/// but ONLY when they materially differ from what is already recorded there.
///
/// This is the core of agent-request fixture staleness detection, factored out
/// of [`ScenarioPlayer::save_agent_request`] so it can be tested at the lowest
/// layer against an explicit path (no process-global env var, no races):
///
/// - Extracts + canonicalizes the tool definitions ([`canonical_tool_definitions`]).
///   If the request declares no tools, nothing is written.
/// - Re-canonicalizes any existing fixture and compares; the fixture is
///   rewritten IFF the canonicalized tool definitions differ. Volatile
///   system-prompt / sampling / ordering churn therefore never produces a diff.
///
/// Returns `Ok(true)` when the fixture was (re)written, `Ok(false)` when it was
/// left untouched (unchanged, or no tools to record).
pub fn write_tool_definitions_fixture(
    request_file: &std::path::Path,
    request_body: &JsonValue,
) -> Result<bool> {
    // The fixture content is the canonicalized tool definitions ONLY —
    // extracted, key-sorted, cache_control-stripped, and tool-sorted by
    // canonical capability name. Everything else (system prompt, messages,
    // sampling params, beta/cache/metadata/stream) is discarded here.
    let Some(tool_definitions) = canonical_tool_definitions(request_body) else {
        tracing::debug!("Request declares no tools, skipping agent-request save");
        return Ok(false);
    };

    let new_json =
        serde_json::to_string_pretty(&tool_definitions).map_err(|e| Error::Scenario {
            message: format!("Failed to serialize tool definitions: {}", e),
        })?;

    // Compare the CANONICALIZED tool definitions (not the whole body): rewrite
    // the fixture IFF they differ. Re-canonicalize the existing file so a
    // fixture written by an older format still compares equal when the tool
    // definitions are unchanged.
    if request_file.exists() {
        if let Ok(existing) = std::fs::read_to_string(request_file) {
            if let Ok(existing_value) = serde_json::from_str::<JsonValue>(&existing) {
                if canonicalize_json_value(&existing_value) == tool_definitions {
                    tracing::debug!(
                        "Tool definitions unchanged, skipping write: {}",
                        request_file.display()
                    );
                    return Ok(false);
                }
            }
        }
    }

    std::fs::write(request_file, &new_json).map_err(|e| Error::Scenario {
        message: format!("Failed to write agent request: {}", e),
    })?;

    Ok(true)
}

/// The file name of every agent-request fixture.
///
/// The fixture is the canonicalized tool-definition set (see
/// [`canonical_tool_definitions`]), so it is named for what it is — `tools.json`
/// — rather than the volatile request it was extracted from.
pub const AGENT_REQUEST_FIXTURE_FILE: &str = "tools.json";

/// The file name of the full-request fixture written alongside
/// [`AGENT_REQUEST_FIXTURE_FILE`] ONLY when the archive is redirected to a
/// throwaway directory (the `LLM_API_PROXY_AGENT_REQUESTS_DIR` seam that e2e
/// tests use).
///
/// Unlike `tools.json` — which is the canonicalized tool-definition set only —
/// `request.json` carries the FULL captured request body (`tools` + `system` +
/// `messages`/`input`), so tests that must assert on the system prompt (the
/// Extras skill-in-`system` proof, EX2b) can read it directly without any new
/// proxy introspection endpoint. It is deliberately NEVER written into the
/// git-tracked canonical corpus: the offline capture path
/// ([`capture_agent_request`]) does not touch it.
pub const AGENT_REQUEST_FULL_FIXTURE_FILE: &str = "request.json";

/// Persist the full request body to `request_file` (typically
/// `<base_dir>/{agent}/{version}/request.json`).
///
/// The companion to [`write_tool_definitions_fixture`], used only by the
/// runtime save path when the archive has been redirected to a throwaway
/// directory. It always rewrites (the body is small and the directory is a
/// per-run temp), so the latest captured request is always readable by a test.
pub fn write_full_request_fixture(
    request_file: &std::path::Path,
    request_body: &JsonValue,
) -> Result<()> {
    let json = serde_json::to_string_pretty(request_body).map_err(|e| Error::Scenario {
        message: format!("Failed to serialize full request: {}", e),
    })?;
    std::fs::write(request_file, json).map_err(|e| Error::Scenario {
        message: format!("Failed to write full agent request: {}", e),
    })?;
    Ok(())
}

/// Resolve the single canonical root under which agent-request fixtures live.
///
/// Every consumer resolves the fixture location through this one function, so
/// there is exactly one canonical root:
///
/// 1. `LLM_API_PROXY_AGENT_REQUESTS_DIR`, when set and non-empty — this is how
///    test harnesses (and scratch captures) redirect the archive to a throwaway
///    temp directory so runs never mutate the git-tracked fixtures.
/// 2. Otherwise the repository's canonical `agent-requests/` directory, located
///    by walking up from the current directory for a `.git` marker. This keeps
///    the default stable regardless of which sub-directory the process happens
///    to run from.
/// 3. Otherwise `<cwd>/agent-requests` as a last resort (e.g. when running
///    outside a git checkout).
pub fn agent_requests_base_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("LLM_API_PROXY_AGENT_REQUESTS_DIR") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }

    let cwd = std::env::current_dir().map_err(|e| Error::Scenario {
        message: format!("Failed to get current directory: {}", e),
    })?;

    // Walk up for the repository root (the directory containing `.git`) and
    // anchor the canonical `agent-requests/` there.
    let mut cursor = cwd.as_path();
    loop {
        if cursor.join(".git").exists() {
            return Ok(cursor.join("agent-requests"));
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => break,
        }
    }

    Ok(cwd.join("agent-requests"))
}

/// Capture (record/refresh) an agent-request fixture in the canonical layout.
///
/// This is the single capture entrypoint shared by the runtime save path
/// ([`ScenarioPlayer::save_agent_request`]) and the offline capture command
/// (the `capture-agent-request-fixtures` binary + `just` target). It resolves
/// the fixture path as `<base_dir>/{agent}/{version}/tools.json`, creates the
/// directory tree, and writes the canonicalized tool definitions IFF they
/// materially differ from what is already recorded (see
/// [`write_tool_definitions_fixture`]).
///
/// Returns `Ok(true)` when the fixture was (re)written, `Ok(false)` when it was
/// left untouched (tool definitions unchanged, or the request declares no
/// tools).
pub fn capture_agent_request(
    base_dir: &std::path::Path,
    agent: &str,
    version: &str,
    request_body: &JsonValue,
) -> Result<bool> {
    let version_dir = base_dir.join(agent).join(version);
    std::fs::create_dir_all(&version_dir).map_err(|e| Error::Scenario {
        message: format!("Failed to create agent-requests directory: {}", e),
    })?;

    let fixture_file = version_dir.join(AGENT_REQUEST_FIXTURE_FILE);
    write_tool_definitions_fixture(&fixture_file, request_body)
}

impl ScenarioPlayer {
    /// Create a new scenario player
    pub async fn new(config: Arc<RwLock<ProxyConfig>>) -> Result<Self> {
        let (scenario_records, workspace_root, agent_requests_dir) = {
            let config_guard = config.read().await;
            let mut sources = Vec::new();
            if let Some(scenario_dir) = &config_guard.scenario.scenario_dir {
                sources.push(ScenarioSource::Directory(PathBuf::from(scenario_dir)));
            }
            if let Some(scenario_file) = &config_guard.scenario.scenario_file {
                sources.push(ScenarioSource::File(PathBuf::from(scenario_file)));
            }
            let scenario_defines = config_guard.scenario.scenario_defines.clone();
            let agent_requests_dir = config_guard.scenario.agent_requests_dir.clone();
            drop(config_guard);
            let workspace_root =
                Self::workspace_root_from_scenario_defines(scenario_defines.as_deref());
            if sources.is_empty() {
                (Vec::new(), workspace_root, agent_requests_dir)
            } else {
                let symbols = scenario_defines
                    .as_ref()
                    .map(|v| SymbolTable::from_kv_pairs(v))
                    .unwrap_or_else(|| SymbolTable::from_env_var("AH_SCENARIO_DEFINES"));
                let records = ScenarioLoader::from_sources_with_symbols(sources, symbols)
                    .map_err(|e| Error::Scenario {
                        message: format!("Failed to load scenarios: {}", e),
                    })?
                    .into_records();
                (records, workspace_root, agent_requests_dir)
            }
        };
        for record in &scenario_records {
            Self::validate_scenario(&record.scenario)?;
        }
        let tool_profiles = Arc::new(match workspace_root {
            Some(root) => tool_profiles::ToolProfiles::with_workspace_root(root),
            None => tool_profiles::ToolProfiles::new(),
        });

        Ok(Self {
            config,
            agent_requests_dir,
            scenarios: scenario_records,
            active_sessions: HashMap::new(),
            observed_declared_tools: HashMap::new(),
            observed_declared_custom_tools: HashMap::new(),
            role_cache: HashMap::new(),
            tool_profiles,
            role_terminal_gates: std::sync::Mutex::new(HashMap::new()),
            last_response_hold: None,
        })
    }

    fn workspace_root_from_scenario_defines(defines: Option<&[String]>) -> Option<PathBuf> {
        const WORKSPACE_DEFINE_KEYS: [&str; 4] =
            ["workspace_root", "workspaceRoot", "cwd", "workspace"];
        let env_defines;
        let defines = if let Some(defines) = defines {
            defines
        } else {
            env_defines = std::env::var("AH_SCENARIO_DEFINES")
                .ok()
                .map(|raw| {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|define| !define.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            &env_defines
        };

        for wanted_key in WORKSPACE_DEFINE_KEYS {
            for define in defines {
                let Some((key, value)) = define.split_once('=') else {
                    continue;
                };
                if key.trim() == wanted_key {
                    let value = value.trim();
                    if !value.is_empty() {
                        return Some(PathBuf::from(value));
                    }
                }
            }
        }

        None
    }

    /// Log a transport-level request that does not advance scenario playback.
    ///
    /// Some transports send metadata-only requests before the conversational
    /// turn. In particular, Codex WebSocket clients declare their tool catalog
    /// in a `generate: false` warmup. Those requests still belong in raw
    /// request captures even though they must not consume a scenario step.
    pub async fn log_observed_request(&mut self, request: &ProxyRequest) -> Result<()> {
        self.log_request(request).await?;

        let declared_tools = tool_profiles::DeclaredTools::from_request_payload(&request.payload);
        if declared_tools.is_empty() {
            return Ok(());
        }
        let declared_custom_tools = declared_custom_tool_names(&request.payload);
        let session_id = self.extract_session_id(request)?;
        self.observed_declared_tools.insert(session_id.clone(), declared_tools.clone());
        self.observed_declared_custom_tools
            .insert(session_id.clone(), declared_custom_tools.clone());
        let role_prefix = format!("{session_id}::");
        for (key, session) in &mut self.active_sessions {
            if key == &session_id || key.starts_with(&role_prefix) {
                session.declared_tools = declared_tools.clone();
                session.declared_custom_tools = declared_custom_tools.clone();
            }
        }
        Ok(())
    }

    /// Play a request using scenario playback (implements the full mock server algorithm)
    pub async fn play_request(&mut self, request: &ProxyRequest) -> Result<ProxyResponse> {
        self.last_response_hold = None;
        // Log complete request with headers and body for debugging and tool changes tracking
        self.log_request(request).await?;

        // Handle FORCE_TOOLS_VALIDATION_FAILURE environment variable (tool changes tracking)
        self.handle_force_validation_failure(&request.payload, &request.headers).await?;

        // Extract session ID from API key (session isolation principle)
        let session_id = self.extract_session_id(request)?;

        // Determine agent type from request
        let agent_type = self.determine_agent_type(request);

        // Get backend style from config for cross-style translation testing
        let backend_style =
            {
                let config = self.config.read().await;
                config.scenario.backend_style.as_ref().and_then(|s| {
                    match s.to_lowercase().as_str() {
                        "openai" => Some(crate::converters::ApiFormat::OpenAI),
                        "anthropic" => Some(crate::converters::ApiFormat::Anthropic),
                        _ => None,
                    }
                })
            };

        // Find matching scenario first (before borrowing sessions mutably)
        let scenario = self.find_scenario_for_request(request)?;
        let scenario = scenario.clone();

        // Determine role for multi-role scenarios using three mechanisms:
        // 1. Explicit X-AH-E2E-Role header (test infrastructure)
        // 2. API key pattern: "test-key-<role>" (agent wrapper scripts)
        // 3. Initial prompt content matching against server.roles config
        let role = self.identify_role_for_session(request, &scenario, &session_id);

        let session_key = scenario_session_key(&session_id, role.as_deref());
        let warmup_declared_tools =
            self.observed_declared_tools.get(&session_id).cloned().unwrap_or_default();
        let warmup_declared_custom_tools = self
            .observed_declared_custom_tools
            .get(&session_id)
            .cloned()
            .unwrap_or_default();

        // Get or create session for this API key and role. Sub-agents may
        // inherit the parent key, but their scenario cursors must stay separate.
        let tool_profiles = self.tool_profiles.clone();
        let (agent_version, vars_file) = {
            let config = self.config.read().await;
            (
                config.scenario.agent_version.clone().unwrap_or_else(|| "unknown".to_string()),
                config.scenario.vars_file.clone(),
            )
        };
        let session = self.active_sessions.entry(session_key.clone()).or_insert_with(|| {
            let mut s = ScenarioSession::new(
                session_key.clone(),
                tool_profiles,
                agent_type,
                agent_version,
                backend_style,
            );
            s.role = role.clone();
            s.declared_tools = warmup_declared_tools.clone();
            s.declared_custom_tools = warmup_declared_custom_tools.clone();
            s.vars_file = vars_file.clone();
            s
        });
        if session.declared_tools.is_empty() && !warmup_declared_tools.is_empty() {
            session.declared_tools = warmup_declared_tools;
            session.declared_custom_tools = warmup_declared_custom_tools;
        }
        // Update role if session was created without one (first request didn't have enough info)
        if session.role.is_none() {
            session.role = role.clone();
        }

        // Process the request using the full algorithm
        let response = session.process_request(request, &scenario).await?;
        self.last_response_hold = session.take_pending_hold();

        // Drive interrupt-held child release state machines after assembling a
        // parent response. The transport waits without this player's write
        // lock, so the following parent turn can release a held child.
        self.note_parent_turn_for_interrupt_holds(
            &scenario,
            role.as_deref(),
            &session_id,
            &response,
        );

        // Log response for debugging and tool changes tracking
        self.log_response(request, &response).await?;

        Ok(response)
    }

    /// Return the role configuration for a child request. Role matching remains
    /// scenario-driven through `promptContains`; no project prompt is embedded
    /// in the proxy.
    fn role_name_for_request(&self, request: &ProxyRequest, scenario: &Scenario) -> Option<String> {
        let mut role = self.identify_role(request, scenario);
        if role.as_deref().is_none_or(|role| role == "main_agent") {
            if let Ok(session_id) = self.extract_session_id(request) {
                if let Some(cached_role) = Self::role_cache_key(request, &session_id)
                    .and_then(|cache_key| self.role_cache.get(&cache_key))
                {
                    role = Some(cached_role.clone());
                }
            }
        }
        role
    }

    fn role_config_for_request(
        &self,
        request: &ProxyRequest,
    ) -> Option<(&Scenario, String, &RoleConfig)> {
        let scenario = self.find_scenario_for_request(request).ok()?;
        let Some(server) = &scenario.server else {
            return None;
        };
        let Some(roles) = &server.roles else {
            return None;
        };
        let role_name = self.role_name_for_request(request, scenario)?;
        // A role INSTANCE (`explore#style=Minimalist`) is configured by its
        // declaration, so the lookup reads the declared name back out of it.
        let role_config = roles.get(role_base_name(&role_name))?;
        Some((scenario, role_name, role_config))
    }

    fn role_terminal_gate_key(
        scenario: &Scenario,
        session_id: &str,
        role_name: &str,
    ) -> RoleTerminalGateKey {
        RoleTerminalGateKey {
            scenario_name: scenario.name.clone(),
            session_id: session_id.to_string(),
            role_name: role_name.to_string(),
        }
    }

    fn role_terminal_gate(
        &self,
        scenario: &Scenario,
        session_id: &str,
        role_name: &str,
    ) -> Arc<RoleTerminalGate> {
        let key = Self::role_terminal_gate_key(scenario, session_id, role_name);
        let mut gates = self
            .role_terminal_gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gates.entry(key).or_insert_with(|| Arc::new(RoleTerminalGate::new())).clone()
    }

    fn existing_role_terminal_gate(
        &self,
        scenario: &Scenario,
        session_id: &str,
        role_name: &str,
    ) -> Option<Arc<RoleTerminalGate>> {
        let key = Self::role_terminal_gate_key(scenario, session_id, role_name);
        self.role_terminal_gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
    }

    fn note_parent_turn_for_interrupt_holds(
        &self,
        scenario: &Scenario,
        request_role: Option<&str>,
        session_id: &str,
        response: &ProxyResponse,
    ) {
        let Some(roles) = scenario.server.as_ref().and_then(|server| server.roles.as_ref()) else {
            return;
        };
        let request_role = request_role.map(role_base_name);
        for (role_name, role_config) in roles {
            if role_config.hold_until_interrupt != Some(true)
                || role_config.parent_role.as_deref() != request_role
            {
                continue;
            }
            let Some(gate) =
                self.existing_role_terminal_gate(scenario, session_id, role_name.as_str())
            else {
                continue;
            };
            if !gate.released.load(std::sync::atomic::Ordering::Acquire) {
                gate.note_parent_turn(response);
            }
        }
    }

    /// Return a hold for a matching disposable child's terminal response.
    /// Scenario playback and all tool-bearing responses complete before this
    /// hold is awaited at the transport boundary.
    pub fn request_post_response_hold_handle(
        &self,
        request: &ProxyRequest,
        response: &ProxyResponse,
    ) -> Option<Arc<RoleTerminalGate>> {
        let (scenario, role_name, role_config) = self.role_config_for_request(request)?;
        if role_config.parent_waits_for_terminal_after_tool.is_none()
            && role_config.hold_until_interrupt != Some(true)
        {
            return None;
        }
        let session_id = self.extract_session_id(request).ok()?;
        let session_key = scenario_session_key(&session_id, Some(&role_name));
        let gate_role = role_base_name(&role_name);
        let session = self.active_sessions.get(&session_key)?;
        let role_is_terminal = session.scenario_started
            && scenario.timeline.iter().skip(session.current_event_index).all(|tagged| {
                !session.event_visible(tagged)
                    || matches!(&tagged.event, TimelineEvent::Complete { complete: true })
            });
        if !role_is_terminal || !(200..300).contains(&response.status) {
            return None;
        }
        let gate = self.role_terminal_gate(scenario, &session_id, gate_role);
        let contains_tool_call = response_contains_tool_call(response);
        let terminal_ready = gate.note_child_response(contains_tool_call);
        if role_config.hold_until_interrupt == Some(true)
            && terminal_ready
            && !gate.released.load(std::sync::atomic::Ordering::Acquire)
        {
            return Some(gate);
        }
        None
    }

    /// The delay the request's role declares with `responseDelayMs`, if any.
    ///
    /// Resolved after [`Self::play_request`] so the role the request was
    /// actually served under (including a role cached for its client identity)
    /// is the one consulted. The transport sleeps for it without the player
    /// lock, so a delayed role never stalls another role's playback; that is the
    /// whole point of the field, which exists to make two concurrent
    /// conversations of one agent overlap for an observable interval.
    pub fn response_delay_for_request(
        &self,
        request: &ProxyRequest,
    ) -> Option<std::time::Duration> {
        let (_, _, role_config) = self.role_config_for_request(request)?;
        role_config
            .response_delay_ms
            .filter(|ms| *ms > 0)
            .map(std::time::Duration::from_millis)
    }

    /// The `hold` of the response [`Self::play_request`] assembled last
    /// (Scenario-Format.md, `llmResponse` element `hold`), cleared by reading
    /// it. Taken under the same player lock as the request was played, and
    /// served by the transport after that lock is released, like
    /// [`Self::response_delay_for_request`].
    pub fn take_response_hold(&mut self) -> Option<std::time::Duration> {
        self.last_response_hold.take()
    }

    /// Return the role-terminal gate selected by a parent tool-result ID.
    /// The transport awaits this without the player write lock so the child can
    /// advance its independent scenario cursor regardless of arrival order.
    pub fn parent_wait_for_child_terminal_handle(
        &self,
        request: &ProxyRequest,
    ) -> Option<ParentTerminalGateHandle> {
        let scenario = self.find_scenario_for_request(request).ok()?;
        let roles = scenario.server.as_ref()?.roles.as_ref()?;
        let request_role = self.role_name_for_request(request, scenario)?;
        // The barrier is declared between DECLARED roles, so a request served
        // by an instance of a pattern role joins on its declaration.
        let request_role = role_base_name(&request_role).to_string();
        let result_ids = request_tool_result_ids_in_order(request);
        let session_id = self.extract_session_id(request).ok()?;

        let latest_match = roles
            .iter()
            .filter_map(|(role_name, role_config)| {
                let trigger = role_config.parent_waits_for_terminal_after_tool.as_ref()?;
                if role_config.parent_role.as_deref() != Some(request_role.as_str()) {
                    return None;
                }
                let result_position = result_ids.iter().rposition(|id| id == trigger)?;
                Some((result_position, role_name, trigger))
            })
            .max_by(
                |(left_position, left_role, _), (right_position, right_role, _)| {
                    left_position.cmp(right_position).then_with(|| left_role.cmp(right_role))
                },
            );
        let (_, role_name, trigger_tool_use_id) = latest_match?;
        Some(ParentTerminalGateHandle {
            role_name: role_name.clone(),
            trigger_tool_use_id: trigger_tool_use_id.clone(),
            gate: self.role_terminal_gate(scenario, &session_id, role_name),
        })
    }

    /// Determine agent type from request or configuration
    fn determine_agent_type(&self, request: &ProxyRequest) -> tool_profiles::AgentSoftware {
        // First try to determine from config
        if let Ok(config_guard) = self.config.try_read() {
            if let Some(agent_type_str) = &config_guard.scenario.agent_type {
                // Use centralized FromStr parsing with fallback to Claude
                return agent_type_str
                    .parse::<tool_profiles::AgentSoftware>()
                    .unwrap_or(tool_profiles::AgentSoftware::Claude);
            }
        }

        // Fall back to API format detection
        match request.client_format {
            ApiFormat::Anthropic => tool_profiles::AgentSoftware::Claude,
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => tool_profiles::AgentSoftware::Codex,
        }
    }

    /// Extract session ID from API request (session isolation by API key)
    fn extract_session_id(&self, request: &ProxyRequest) -> Result<String> {
        // Default session for testing
        Ok(request_api_key(request).unwrap_or("default-session").to_string())
    }

    /// Validate tool definitions from client requests (tool changes tracking)
    pub async fn validate_tool_definitions(
        &self,
        tool_definitions: &[serde_json::Value],
        request_body: &serde_json::Value,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        let strict = self.config.read().await.scenario.strict_tools_validation;
        self.validate_tool_definitions_with_strict(tool_definitions, request_body, strict, headers)
            .await
    }

    /// Validate tool definitions with explicit strict mode control
    pub async fn validate_tool_definitions_with_strict(
        &self,
        tool_definitions: &[serde_json::Value],
        request_body: &serde_json::Value,
        strict: bool,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        if tool_definitions.is_empty() {
            return Ok(());
        }

        // Check FORCE_TOOLS_VALIDATION_FAILURE environment variable
        let force_validation_failure = std::env::var("FORCE_TOOLS_VALIDATION_FAILURE")
            .unwrap_or_default()
            .to_lowercase();

        let force_failure_enabled =
            matches!(force_validation_failure.as_str(), "1" | "true" | "yes");

        // Get agent type from config
        let config_guard = self.config.read().await;
        let agent_type = config_guard.scenario.agent_type.as_deref().unwrap_or("claude");
        let agent_version = config_guard.scenario.agent_version.as_deref().unwrap_or("unknown");

        let agent_type_enum = tool_profiles::AgentSoftware::from_str_flexible(agent_type)
            .unwrap_or(tool_profiles::AgentSoftware::Claude);

        let valid_tools = self.tool_profiles.valid_tools_for_agent_type(agent_type_enum);

        if self.agent_request_archive_override_set() {
            self.save_agent_request(
                request_body,
                "observed_tools",
                "Capturing observed tool-bearing request",
                agent_version,
                headers,
            )?;
        }

        // Judge the CALLABLE tools, which is not the same list as the top-level
        // entries. Codex 0.144+ groups its tools under `type: "namespace"`
        // wrappers whose own `name` (`functions`, `clock`, `collaboration`) is
        // not a tool at all, so reading the top level directly reported three
        // phantom unknown tools per request and missed every real one.
        let declared = tool_profiles::DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": tool_definitions,
        }));
        // Sorted so the warnings and any strict-mode failure are deterministic.
        let mut declared_names: Vec<&str> = declared.names().collect();
        declared_names.sort_unstable();

        for tool_name in declared_names {
            // Force validation failure if FORCE_TOOLS_VALIDATION_FAILURE is set
            let is_invalid = !valid_tools.contains(tool_name) || force_failure_enabled;
            if !is_invalid {
                continue;
            }

            let error_msg = if force_failure_enabled {
                format!(
                    "Tool validation forced to fail by FORCE_TOOLS_VALIDATION_FAILURE for '{}'",
                    tool_name
                )
            } else {
                format!(
                    "Tool '{}' is not in the valid tools profile for {}",
                    tool_name, agent_type
                )
            };

            tracing::warn!("TOOLS VALIDATION ERROR: {}", error_msg);

            // Save the request for tracking tool definition changes
            self.save_agent_request(request_body, tool_name, &error_msg, agent_version, headers)?;

            // Check if strict validation is enabled
            if strict {
                return Err(Error::Scenario {
                    message: format!("Strict tools validation failed: {}", error_msg),
                });
            }
        }

        Ok(())
    }

    fn configured_agent_requests_dir(&self) -> Option<PathBuf> {
        self.agent_requests_dir.clone()
    }

    /// Resolve the runtime capture destination from EXPLICIT sources only.
    ///
    /// Priority: the per-proxy `config.scenario.agent_requests_dir`, then the
    /// `LLM_API_PROXY_AGENT_REQUESTS_DIR` override (when set and non-empty).
    /// Unlike [`agent_requests_base_dir`], this deliberately does NOT fall back
    /// to the git-tracked canonical `agent-requests/` corpus.
    ///
    /// That missing fallback is what makes concurrent tests safe: several tests
    /// race on the process-global override env var, and the old committed-tree
    /// fallback let a capture that fired while the var was unset (or before it
    /// was set) leak junk fixtures into the repo. With no explicit destination
    /// the runtime capture simply no-ops. Corpus refreshes go exclusively
    /// through the offline `capture-agent-request-fixtures` binary, which passes
    /// an explicit `--out`.
    fn explicit_agent_requests_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = self.configured_agent_requests_dir() {
            return Some(dir);
        }
        match std::env::var_os("LLM_API_PROXY_AGENT_REQUESTS_DIR") {
            Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
            _ => None,
        }
    }

    fn agent_request_archive_override_set(&self) -> bool {
        self.explicit_agent_requests_dir().is_some()
    }

    /// Handle FORCE_TOOLS_VALIDATION_FAILURE environment variable for tool changes tracking
    async fn handle_force_validation_failure(
        &self,
        request_body: &serde_json::Value,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        let force_validation_failure = std::env::var("FORCE_TOOLS_VALIDATION_FAILURE")
            .unwrap_or_default()
            .to_lowercase();

        let force_failure_enabled =
            matches!(force_validation_failure.as_str(), "1" | "true" | "yes");

        if force_failure_enabled {
            // Get agent type from config for directory structure
            let config_guard = self.config.read().await;
            let agent_type = config_guard.scenario.agent_type.as_deref().unwrap_or("claude");
            let agent_version = config_guard.scenario.agent_version.as_deref().unwrap_or("unknown");

            self.save_agent_request(
                request_body,
                &format!("{}_request", agent_type),
                &format!("Capturing real {} request", agent_type),
                agent_version,
                headers,
            )?;
        }

        Ok(())
    }

    /// Log complete response for debugging and tool changes tracking
    async fn log_response(&self, request: &ProxyRequest, response: &ProxyResponse) -> Result<()> {
        let request_log_template = self.logging_template();
        if request_log_template.as_deref() == Some("none") {
            return Ok(());
        }

        let log_responses = env_flag("LLM_API_PROXY_LOG_RESPONSES", false);
        if !log_responses {
            return Ok(());
        }

        let api_key = self.extract_session_id(request).unwrap_or_else(|_| "unknown".to_string());
        let scenario_name = self.current_scenario_name(request);

        let log_path = request_log_template
            .unwrap()
            .replace("{scenario}", &scenario_name)
            .replace("{key}", &api_key);

        let mut entry = JsonMap::new();
        entry.insert("timestamp".into(), json!(Utc::now().to_rfc3339()));
        entry.insert("type".into(), json!("response"));
        entry.insert("method".into(), json!("POST"));
        let remote_compaction = request_remote_compaction(request);
        entry.insert(
            "path".into(),
            json!(match request.client_format {
                ApiFormat::OpenAI => "/v1/chat/completions",
                ApiFormat::OpenAIResponses
                    if remote_compaction
                        == Some(crate::compaction::RemoteCompaction::CompactEndpoint) =>
                {
                    crate::compaction::RESPONSES_COMPACT_PATH
                }
                ApiFormat::OpenAIResponses => "/v1/responses",
                ApiFormat::Anthropic => "/v1/messages",
            }),
        );
        if let Some(kind) = remote_compaction {
            entry.insert("remote_compaction".into(), json!(kind.label()));
        }
        entry.insert("request_id".into(), json!(request.request_id.clone()));
        entry.insert("client_format".into(), json!(request.client_format));
        entry.insert("scenario".into(), json!(scenario_name));
        entry.insert("api_key".into(), json!(api_key));
        entry.insert(
            "api_key_sha256".into(),
            json!(request_api_key_sha256(request)),
        );
        entry.insert("status".into(), json!(response.status));
        entry.insert("response".into(), response.payload.clone());
        if let Some(sse_data) = &response.sse_data {
            entry.insert("sse_data".into(), json!(sse_data));
        }
        entry.insert("response_headers".into(), json!(response.headers.clone()));

        let minimize_logs = self.config.read().await.scenario.minimize_logs;
        self.write_log_entry(&log_path, JsonValue::Object(entry), minimize_logs)
    }

    /// Log a complete request through the single [`RequestRecorder`] mechanism.
    ///
    /// This is the chat (HTTP OpenAI/Anthropic/Responses + Codex WebSocket
    /// warmup) wire adapter: it extracts the declared tool catalogue
    /// ([`declared_tool_definitions`]) and hands a [`CapturedRequest`] to the
    /// recorder, which is the ONE place a request dump is written. The amp
    /// backend feeds the same recorder via a hook; cursor records an empty tool
    /// set. Debugging metadata (headers / scenario / api_key / path /
    /// client_format) rides along in [`CapturedRequest::extra`], so the
    /// consolidated dump is a superset of the per-adapter debug log it replaced.
    async fn log_request(&self, request: &ProxyRequest) -> Result<()> {
        let request_log_template = self.logging_template();
        if request_log_template.as_deref() == Some("none") {
            return Ok(());
        }

        let log_headers = env_flag("LLM_API_PROXY_LOG_HEADERS", true);
        let log_body = env_flag("LLM_API_PROXY_LOG_BODY", true);

        if !log_headers && !log_body {
            return Ok(());
        }

        let api_key = self.extract_session_id(request).unwrap_or_else(|_| "unknown".to_string());
        let scenario_name = self.current_scenario_name(request);

        let log_path = request_log_template
            .unwrap()
            .replace("{scenario}", &scenario_name)
            .replace("{key}", &api_key);

        let remote_compaction = request_remote_compaction(request);
        let path = match request.client_format {
            ApiFormat::OpenAI => "/v1/chat/completions",
            ApiFormat::OpenAIResponses
                if remote_compaction
                    == Some(crate::compaction::RemoteCompaction::CompactEndpoint) =>
            {
                crate::compaction::RESPONSES_COMPACT_PATH
            }
            ApiFormat::OpenAIResponses => "/v1/responses",
            ApiFormat::Anthropic => "/v1/messages",
        };

        let (agent_type, agent_version, minimize_logs) = {
            let config_guard = self.config.read().await;
            (
                config_guard.scenario.agent_type.clone().unwrap_or_else(|| "claude".to_string()),
                config_guard
                    .scenario
                    .agent_version
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                config_guard.scenario.minimize_logs,
            )
        };

        let tools = declared_tool_definitions(&request.payload).cloned().unwrap_or_default();
        let full_body = if log_body {
            request.payload.clone()
        } else {
            JsonValue::Null
        };

        let mut extra = JsonMap::new();
        extra.insert("method".into(), json!("POST"));
        extra.insert("path".into(), json!(path));
        extra.insert("client_format".into(), json!(request.client_format));
        extra.insert("scenario".into(), json!(scenario_name));
        extra.insert("api_key".into(), json!(api_key));
        extra.insert(
            "api_key_sha256".into(),
            json!(request_api_key_sha256(request)),
        );
        // EP16: a remote compaction is recorded as such, so a consumer of the
        // log can tell the provider compacted without parsing the wire.
        if let Some(kind) = remote_compaction {
            extra.insert("remote_compaction".into(), json!(kind.label()));
        }
        if log_headers {
            extra.insert("headers".into(), json!(request.headers.clone()));
        }

        let mut captured = CapturedRequest::new(
            agent_type,
            agent_version,
            WireProtocol::Chat,
            tools,
            full_body,
            request.request_id.clone(),
        );
        captured.extra = extra;

        RequestRecorder::new(Some(log_path))
            .with_minimize(minimize_logs)
            .record(&captured)
    }

    fn logging_template(&self) -> Option<String> {
        Some(
            std::env::var("REQUEST_LOG_TEMPLATE")
                .or_else(|_| std::env::var("LLM_API_PROXY_REQUEST_LOG"))
                .unwrap_or_else(|_| "none".to_string()),
        )
    }

    fn current_scenario_name(&self, request: &ProxyRequest) -> String {
        request
            .headers
            .get("x-scenario-name")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn write_log_entry(&self, log_path: &str, entry: JsonValue, minimize: bool) -> Result<()> {
        let json_string = if minimize {
            serde_json::to_string(&entry).unwrap_or_else(|_| "{}".to_string())
        } else {
            serde_json::to_string_pretty(&entry).unwrap_or_else(|_| "{}".to_string())
        };

        if log_path == "stdout" {
            use std::io::{self, Write};
            let _ = writeln!(io::stdout(), "{}", json_string);
            return Ok(());
        }

        if let Some(parent) = std::path::Path::new(log_path).parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Scenario {
                message: format!("Failed to create log directory: {}", e),
            })?;
        }

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(|e| Error::Scenario {
                message: format!("Failed to open log file {}: {}", log_path, e),
            })?;

        use std::io::Write;
        writeln!(file, "{}", json_string).map_err(|e| Error::Scenario {
            message: format!("Failed to write to log file {}: {}", log_path, e),
        })?;

        Ok(())
    }

    /// Validate tool calls from client requests
    pub async fn validate_tool_calls(
        &self,
        tool_calls: &[serde_json::Value],
        request_body: &serde_json::Value,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        let strict = self.config.read().await.scenario.strict_tools_validation;
        self.validate_tool_calls_with_strict(tool_calls, request_body, strict, headers)
            .await
    }

    /// Validate tool calls with explicit strict mode control
    pub async fn validate_tool_calls_with_strict(
        &self,
        tool_calls: &[serde_json::Value],
        request_body: &serde_json::Value,
        strict: bool,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        if tool_calls.is_empty() {
            return Ok(());
        }

        // Check FORCE_TOOLS_VALIDATION_FAILURE environment variable
        let force_validation_failure = std::env::var("FORCE_TOOLS_VALIDATION_FAILURE")
            .unwrap_or_default()
            .to_lowercase();

        let force_failure_enabled =
            matches!(force_validation_failure.as_str(), "1" | "true" | "yes");

        // Get agent type from config
        let config_guard = self.config.read().await;
        let agent_type = config_guard.scenario.agent_type.as_deref().unwrap_or("claude");
        let agent_version = config_guard.scenario.agent_version.as_deref().unwrap_or("unknown");

        let agent_type_enum = tool_profiles::AgentSoftware::from_str_flexible(agent_type)
            .unwrap_or(tool_profiles::AgentSoftware::Claude);

        let valid_tools = self.tool_profiles.valid_tools_for_agent_type(agent_type_enum);

        for tool_call in tool_calls {
            let tool_name = tool_call
                .get("name")
                .or_else(|| tool_call.get("function").and_then(|f| f.get("name")))
                .and_then(|n| n.as_str())
                .unwrap_or("unknown_tool");

            // Force validation failure if FORCE_TOOLS_VALIDATION_FAILURE is set
            let is_invalid = !valid_tools.contains(tool_name) || force_failure_enabled;

            if is_invalid {
                let error_msg = if force_failure_enabled {
                    format!(
                        "Tool validation forced to fail by FORCE_TOOLS_VALIDATION_FAILURE for '{}'",
                        tool_name
                    )
                } else {
                    format!("Unknown tool '{}' for profile '{}'", tool_name, agent_type)
                };

                tracing::warn!("TOOLS VALIDATION ERROR: {}", error_msg);
                tracing::info!(
                    "TOOL CALL DUMP: {}",
                    serde_json::to_string_pretty(tool_call).unwrap_or_default()
                );

                // Save the request for tracking tool definition changes
                self.save_agent_request(
                    request_body,
                    tool_name,
                    &error_msg,
                    agent_version,
                    headers,
                )?;

                // Check if strict validation is enabled
                if strict {
                    return Err(Error::Scenario {
                        message: format!("Strict tools validation failed: {}", error_msg),
                    });
                }
            }
        }

        Ok(())
    }

    /// Extract agent version from User-Agent header.
    ///
    /// Parses patterns like:
    /// - `claude-cli/2.1.2 (external, cli)` → `"2.1.2"`
    /// - `codex_cli_rs/1.2.3 (Mac OS 15.3.0; arm64) iterm` → `"1.2.3"`
    fn extract_version_from_user_agent(
        headers: &std::collections::HashMap<String, String>,
    ) -> Option<String> {
        let ua = headers.get("user-agent")?;
        // Find the first "/" and extract version until space or paren
        let after_slash = ua.split('/').nth(1)?;
        let version = after_slash.split(|c: char| c.is_whitespace() || c == '(').next()?;
        if version.is_empty() {
            None
        } else {
            Some(version.to_string())
        }
    }

    /// Save agent request for tracking tool-definition changes.
    ///
    /// The saved artifact is the CANONICALIZED tool definitions only (see
    /// [`canonical_tool_definitions`]): the tools array extracted from the
    /// request, with each tool's name/description/schema kept, `cache_control`
    /// decorations stripped, object keys sorted, and the tools sorted by
    /// canonical capability name. The entire request envelope (`system`,
    /// `messages`, sampling params, `anthropic_beta`, `metadata`, `stream`, …)
    /// is discarded, so the fixture is a pure function of the tool definitions.
    ///
    /// The file is only (re)written when the canonicalized tool definitions
    /// actually differ from the recorded fixture — a captured request whose
    /// system prompt, sampling params, or key/tool ordering change but whose
    /// tool definitions are identical produces NO diff.
    ///
    /// Version is resolved in priority order:
    /// 1. Global config `agent_version` (explicit override, when not "unknown")
    /// 2. User-Agent header (e.g. `claude-cli/2.1.2`)
    /// 3. `"unknown"`
    ///
    /// The archive base directory is resolved through
    /// [`Self::explicit_agent_requests_dir`] — the per-proxy configured dir or
    /// the `LLM_API_PROXY_AGENT_REQUESTS_DIR` override. E2E test harnesses
    /// (`launcher-commands`, `acp-client-runs-scenario`) set that variable to a
    /// throwaway temp directory. When NEITHER is set this is a no-op: the
    /// runtime path deliberately never writes into the git-tracked canonical
    /// `agent-requests/` corpus (that fallback let concurrent tests racing on
    /// the process-global env var leak junk fixtures). Refreshing the committed
    /// archive is done exclusively by the offline
    /// `capture-agent-request-fixtures` binary (explicit `--out`). The fixture
    /// file is named [`AGENT_REQUEST_FIXTURE_FILE`] (`tools.json`).
    fn save_agent_request(
        &self,
        request_body: &serde_json::Value,
        _tool_name: &str,
        _error_msg: &str,
        config_agent_version: &str,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        // Resolve version: explicit config > User-Agent header > "unknown"
        let agent_version = if config_agent_version != "unknown" {
            config_agent_version.to_string()
        } else {
            Self::extract_version_from_user_agent(headers)
                .unwrap_or_else(|| config_agent_version.to_string())
        };

        // Resolve the archive destination from EXPLICIT sources ONLY (per-proxy
        // config or the `LLM_API_PROXY_AGENT_REQUESTS_DIR` override). The runtime
        // capture path must NEVER fall back to the git-tracked canonical
        // `agent-requests/` corpus: that fallback let parallel tests — which race
        // on the process-global override env var — leak junk fixtures (observed
        // `agent-requests/claude/…` and `agent-requests/codex/unknown/…`) into
        // the committed tree. Corpus refreshes go exclusively through the offline
        // `capture-agent-request-fixtures` binary (explicit `--out`). With no
        // explicit destination we no-op rather than writing into the repo.
        let base_dir = match self.explicit_agent_requests_dir() {
            Some(dir) => dir,
            None => return Ok(()),
        };

        // Get agent type from config for directory structure
        let agent_type = {
            let config_guard = self.config.try_read().ok();
            config_guard
                .and_then(|c| c.scenario.agent_type.clone())
                .unwrap_or_else(|| "claude".to_string())
        };

        if capture_agent_request(&base_dir, &agent_type, &agent_version, request_body)? {
            let fixture_file =
                base_dir.join(&agent_type).join(&agent_version).join(AGENT_REQUEST_FIXTURE_FILE);
            tracing::info!("SAVED AGENT REQUEST: {}", fixture_file.display());
        }

        // We only reach here with an explicit archive destination (a per-proxy
        // configured dir or the `LLM_API_PROXY_AGENT_REQUESTS_DIR` seam e2e tests
        // use), so ALSO persist the full request body alongside `tools.json`.
        // `tools.json` carries only the canonicalized tool definitions, so a test
        // that must assert on the system prompt (the Extras skill-in-`system`
        // proof, EX2b) needs the full body. Because this path never targets the
        // git-tracked corpus, the extra `request.json` never lands there and
        // never disturbs `tools.json` consumers (`capability_registry_fixtures`).
        let version_dir = base_dir.join(&agent_type).join(&agent_version);
        std::fs::create_dir_all(&version_dir).map_err(|e| Error::Scenario {
            message: format!("Failed to create agent-requests directory: {}", e),
        })?;
        write_full_request_fixture(
            &version_dir.join(AGENT_REQUEST_FULL_FIXTURE_FILE),
            request_body,
        )?;
        Ok(())
    }

    /// Validate scenario structure and constraints
    fn validate_scenario(scenario: &Scenario) -> Result<()> {
        let mut declared_tool_roles = HashMap::<&str, Vec<Option<&str>>>::new();
        for tagged in &scenario.timeline {
            let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &tagged.event else {
                continue;
            };
            let Some(tool_id) = agent_tool_use.tool_call_id.as_deref() else {
                continue;
            };
            declared_tool_roles.entry(tool_id).or_default().push(tagged.role.as_deref());
        }
        let mut terminal_gate_triggers = HashMap::<&str, &str>::new();
        if let Some(roles) = scenario.server.as_ref().and_then(|server| server.roles.as_ref()) {
            // A role must say how a request is recognised as belonging to it.
            //
            // The determinism rule for this format is CONTENT-KEYED, NEVER
            // ARRIVAL-ORDER-KEYED: under fan-out several sub-sessions are in
            // flight and their requests interleave in no fixed order, so
            // "answer the third request" has no defined behaviour while "answer
            // the request whose prompt contains `milestone M2`" has exactly one.
            // A role with no predicate is the door that shortcut comes back
            // through, and it comes back by OMISSION rather than by anyone
            // choosing it — so the refusal is here, at load, naming the role,
            // rather than as a puzzling mismatch at request time.
            //
            // Reported for every offending role at once: a scenario that lost
            // its predicates lost them in bulk, and one-at-a-time is a slow way
            // to find that out.
            let silent: Vec<&str> = {
                let mut silent: Vec<&str> = roles
                    .iter()
                    .filter(|(_, config)| !config.declares_routing_predicate())
                    .map(|(name, _)| name.as_str())
                    .collect();
                silent.sort_unstable();
                silent
            };
            if !silent.is_empty() {
                return Err(Error::Scenario {
                    message: format!(
                        "role(s) {} declare no content predicate: add `promptContains` and/or \
                         `promptExcludes` so the role is matched by what its prompt SAYS. A role \
                         the harness routes by its `test-key-<role>` API key or by an \
                         `X-AH-E2E-Role` header must say so with `matchApiKey: true` (or \
                         `matchHeader`), because a role matched by nothing falls back to arrival \
                         order, which is undefined under fan-out",
                        silent
                            .iter()
                            .map(|name| format!("{name:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                });
            }
            for (role_name, role_config) in roles {
                let trigger = role_config.parent_waits_for_terminal_after_tool.as_deref();
                let parent_role = role_config.parent_role.as_deref();
                if role_config.hold_until_interrupt == Some(true) && trigger.is_none() {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} uses holdUntilInterrupt without parentWaitsForTerminalAfterTool"
                        ),
                    });
                }
                if trigger.is_none() && parent_role.is_some() {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} uses parentRole without parentWaitsForTerminalAfterTool"
                        ),
                    });
                }
                let Some(trigger) = trigger else {
                    continue;
                };
                if trigger.trim().is_empty() {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} has an empty parentWaitsForTerminalAfterTool"
                        ),
                    });
                }
                // A barrier names ONE child rollout, and a pattern role names a
                // SET of them — one gate between N siblings and a parent would
                // release on whichever sibling happened to finish first, which
                // is arrival order wearing a causal barrier's clothes. Refused
                // rather than silently shared.
                if role_config.prompt_contains.as_ref().is_some_and(|m| m.is_pattern()) {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} declares parentWaitsForTerminalAfterTool and a \
                             `${{match:…}}` pattern; a causal barrier names one child rollout, so \
                             a role that matches a SET of siblings cannot carry one"
                        ),
                    });
                }
                let Some(parent_role) = parent_role.filter(|role| !role.trim().is_empty()) else {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} uses parentWaitsForTerminalAfterTool without parentRole"
                        ),
                    });
                };
                if parent_role == role_name {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} cannot be its own role-terminal barrier parent"
                        ),
                    });
                }
                if !roles.contains_key(parent_role) {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} references unknown parentRole {parent_role:?}"
                        ),
                    });
                }
                let Some(declared_roles) = declared_tool_roles.get(trigger) else {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} terminal barrier references unknown tool-call ID {trigger:?}"
                        ),
                    });
                };
                if declared_roles.as_slice() != [Some(parent_role)] {
                    return Err(Error::Scenario {
                        message: format!(
                            "role {role_name:?} terminal barrier requires one tool-call ID {trigger:?} owned by parentRole {parent_role:?}, found roles {declared_roles:?}"
                        ),
                    });
                }
                if let Some(previous_role) = terminal_gate_triggers.insert(trigger, role_name) {
                    return Err(Error::Scenario {
                        message: format!(
                            "roles {previous_role:?} and {role_name:?} share terminal barrier tool-call ID {trigger:?}"
                        ),
                    });
                }
            }
        }

        for (index, tagged) in scenario.timeline.iter().enumerate() {
            if let TimelineEvent::LlmResponse { llm_response, meta } = &tagged.event {
                let mut has_thinking = false;
                let mut has_assistant = false;

                for element in llm_response {
                    match element {
                        ResponseElement::Think { .. } => {
                            has_thinking = true;
                        }
                        ResponseElement::Assistant { .. } => {
                            has_assistant = true;
                        }
                        _ => {}
                    }
                }

                // If there's thinking, there must also be an assistant response
                if has_thinking && !has_assistant {
                    return Err(Error::Scenario {
                        message: "llmResponse contains thinking blocks but no assistant responses"
                            .to_string(),
                    });
                }

                let Some(boundary_for) =
                    meta.as_ref().and_then(|value| value.get(TOOL_ROUND_BOUNDARY_FOR_META_KEY))
                else {
                    continue;
                };
                if !llm_response.is_empty() {
                    return Err(Error::Scenario {
                        message: format!(
                            "timeline event {index} uses `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` on a non-empty llmResponse"
                        ),
                    });
                }
                let Some(agent_names) = boundary_for.as_sequence() else {
                    return Err(Error::Scenario {
                        message: format!(
                            "timeline event {index} `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` must be a non-empty agent list"
                        ),
                    });
                };
                if agent_names.is_empty() {
                    return Err(Error::Scenario {
                        message: format!(
                            "timeline event {index} `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` must be a non-empty agent list"
                        ),
                    });
                }
                let mut listed_agents = HashSet::new();
                for name in agent_names {
                    let Some(name) = name.as_str() else {
                        return Err(Error::Scenario {
                            message: format!(
                                "timeline event {index} `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` entries must be agent names"
                            ),
                        });
                    };
                    let Some(agent) = tool_profiles::AgentSoftware::from_str_flexible(name) else {
                        return Err(Error::Scenario {
                            message: format!(
                                "timeline event {index} `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` names unknown agent {name:?}"
                            ),
                        });
                    };
                    if !listed_agents.insert(agent) {
                        return Err(Error::Scenario {
                            message: format!(
                                "timeline event {index} `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` repeats agent {agent}"
                            ),
                        });
                    }
                }

                let previous_action = scenario.timeline[..index]
                    .iter()
                    .rev()
                    .find(|candidate| candidate.role == tagged.role)
                    .is_some_and(|candidate| {
                        matches!(
                            candidate.event,
                            TimelineEvent::AgentToolUse { .. }
                                | TimelineEvent::AgentEdits { .. }
                                | TimelineEvent::AgentQuestion { .. }
                        )
                    });
                let next_action = scenario.timeline[index + 1..]
                    .iter()
                    .find(|candidate| candidate.role == tagged.role)
                    .is_some_and(|candidate| {
                        matches!(
                            candidate.event,
                            TimelineEvent::AgentToolUse { .. }
                                | TimelineEvent::AgentEdits { .. }
                                | TimelineEvent::AgentQuestion { .. }
                        )
                    });
                if !previous_action || !next_action {
                    return Err(Error::Scenario {
                        message: format!(
                            "timeline event {index} `{TOOL_ROUND_BOUNDARY_FOR_META_KEY}` must separate adjacent same-role agent actions"
                        ),
                    });
                }
            }
        }

        Ok(())
    }

    /// Identify the role for a request in a multi-role scenario.
    ///
    /// Three identification mechanisms, in priority order:
    /// 1. Explicit `X-AH-E2E-Role` header (set by test infrastructure)
    /// 2. Sub-agent prompt content when the request inherited `test-key-main_agent`
    /// 3. API key pattern: keys like "test-key-implementation" → role "implementation"
    /// 4. Initial prompt content: match "You are an Implementation Agent" etc.
    fn identify_role(&self, request: &ProxyRequest, scenario: &Scenario) -> Option<String> {
        // 1. Explicit header (highest priority — test infrastructure)
        if let Some(role) = request.headers.get("x-ah-e2e-role") {
            return Some(role.clone());
        }

        // 2. A REMOTE compaction (EP16) belongs to the scenario's compaction
        // role whatever key sent it: it arrives under the conversation's own
        // credential, and only its shape says it is a compaction.
        if request_remote_compaction(request).is_some() {
            if let Some(role) = compaction_role_name(scenario) {
                return Some(role.to_string());
            }
        }

        let api_key_role = request
            .headers
            .get("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .or_else(|| request.headers.get("x-api-key").map(|s| s.as_str()))
            .and_then(|api_key| api_key.strip_prefix("test-key-"));

        // Claude Code and Codex sub-agents inherit the parent API key. Treat
        // test-key-main_agent as a default role, but let a scenario-specific
        // sub-agent prompt marker route that inherited request to its own role.
        if api_key_role == Some("main_agent") {
            if let Some(role) =
                self.identify_prompt_contains_role(request, scenario, Some("main_agent"))
            {
                return Some(role);
            }
        }

        // 3. API key pattern: "test-key-<role>"
        if let Some(role) = api_key_role {
            // Verify the role exists in the scenario's server.roles config
            if let Some(ref server) = scenario.server {
                if let Some(ref roles) = server.roles {
                    if roles.contains_key(role) {
                        return Some(role.to_string());
                    }
                }
            }
            // Even without server.roles config, accept the role from API key
            return Some(role.to_string());
        }

        // 4. Initial prompt content matching against known role prompt prefixes
        let prompt_candidates = extract_prompt_candidates_from_request(request);
        for prompt in &prompt_candidates {
            let role_prefixes = [
                ("startup", "You are the Start-Up Agent"),
                ("manager_agent", "You are the Start-Up Agent"),
                ("implementation", "You are an Implementation Agent"),
                ("coordinator", "You are a Coordinator Agent"),
                ("reviewer", "You are a Review Agent"),
                ("supervisor", "You are the Supervisor Agent"),
            ];

            for (role, prefix) in &role_prefixes {
                if prompt.contains(prefix) {
                    return Some(role.to_string());
                }
            }
        }

        // 5. Scenario-defined prompt_contains matching against system prompt
        self.identify_prompt_contains_role(request, scenario, None)
    }

    fn identify_role_for_session(
        &mut self,
        request: &ProxyRequest,
        scenario: &Scenario,
        session_id: &str,
    ) -> Option<String> {
        let mut role = self.identify_role(request, scenario);

        let Some(cache_key) = Self::role_cache_key(request, session_id) else {
            return role;
        };

        if role.as_deref().is_none_or(|role| role == "main_agent") {
            if let Some(cached_role) = self.role_cache.get(&cache_key) {
                role = Some(cached_role.clone());
            }
        }

        if let Some(role_name) = role.as_ref() {
            // A compaction is a request the agent makes ON its conversation,
            // not a turn of a sub-agent, so it must never become the role the
            // conversation's later turns are routed to (EP16).
            if role_name != "main_agent" && !scenario_role_is_compaction(scenario, role_name) {
                self.role_cache.insert(cache_key, role_name.clone());
            }
        }

        role
    }

    /// Build the stable per-client identity used to retain a scenario role
    /// across cumulative Codex requests that no longer include the delegated
    /// prompt. Newer Codex releases share `prompt_cache_key` between parent and
    /// child threads, so their stable thread IDs take precedence. Older Codex
    /// and other clients retain the prompt-cache behavior.
    fn role_cache_key(request: &ProxyRequest, session_id: &str) -> Option<RoleCacheKey> {
        let codex_thread_id = (request.client_format == ApiFormat::OpenAIResponses)
            .then(|| {
                request
                    .payload
                    .get("client_metadata")
                    .and_then(|metadata| metadata.get("thread_id"))
                    .and_then(JsonValue::as_str)
                    .filter(|thread_id| !thread_id.is_empty())
            })
            .flatten();
        let identity = codex_thread_id
            .map(|thread_id| RoleCacheIdentity::CodexThreadId(thread_id.to_string()))
            .or_else(|| {
                request.payload.get("prompt_cache_key").and_then(JsonValue::as_str).map(
                    |prompt_cache_key| {
                        RoleCacheIdentity::PromptCacheKey(prompt_cache_key.to_string())
                    },
                )
            })?;

        Some(RoleCacheKey {
            session_id: session_id.to_string(),
            identity,
        })
    }

    fn identify_prompt_contains_role(
        &self,
        request: &ProxyRequest,
        scenario: &Scenario,
        exclude_role: Option<&str>,
    ) -> Option<String> {
        if let Some(ref server) = scenario.server {
            if let Some(ref roles) = server.roles {
                let system_prompt = extract_system_prompt_from_request(request);
                let prompt_candidates = extract_prompt_candidates_from_request(request);

                for (role_name, role_config) in roles {
                    if exclude_role == Some(role_name.as_str()) {
                        continue;
                    }
                    let Some(ref contains) = role_config.prompt_contains else {
                        continue;
                    };
                    // An exclusion is checked against EVERY candidate rather
                    // than against the one that matched: a prompt is one
                    // document however the transport split it into blocks, so
                    // a marker that disqualifies the role disqualifies it
                    // wherever it appears.
                    if let Some(ref excludes) = role_config.prompt_excludes {
                        let excluded =
                            system_prompt.as_ref().is_some_and(|sys| excludes.any_present_in(sys))
                                || prompt_candidates
                                    .iter()
                                    .any(|prompt| excludes.any_present_in(prompt));
                        if excluded {
                            continue;
                        }
                    }
                    // Check system prompt first, then user prompt. Every
                    // literal must appear in the SAME text: markers spread
                    // across a system prompt and an unrelated user block are
                    // not evidence that this role's prompt was sent.
                    //
                    // A `${match:…}` placeholder in the predicate names an
                    // INSTANCE of the role rather than the role: N siblings
                    // differing only by an interpolated id are told apart by
                    // what they captured, and each instance holds its own
                    // playback cursor. With no placeholder the captures are
                    // empty and the role's own name is returned unchanged.
                    if let Some(ref sys) = system_prompt {
                        if let Some(captures) = contains.captures_in(sys) {
                            return Some(role_instance_name(role_name, &captures));
                        }
                    }
                    for user_prompt in &prompt_candidates {
                        if let Some(captures) = contains.captures_in(user_prompt) {
                            return Some(role_instance_name(role_name, &captures));
                        }
                    }
                }
            }
        }

        None
    }

    /// Find the appropriate scenario for a request
    fn find_scenario_for_request(&self, request: &ProxyRequest) -> Result<&Scenario> {
        // Try to get scenario name from headers first
        if let Some(scenario_name) = request.headers.get("x-scenario-name") {
            if let Some(record) =
                self.scenarios.iter().find(|record| record.scenario.name == *scenario_name)
            {
                return Ok(&record.scenario);
            }
        }

        // If no scenarios loaded, return error
        if self.scenarios.is_empty() {
            return Err(Error::Scenario {
                message: "No scenarios loaded. Configure scenario_dir in proxy config.".to_string(),
            });
        }

        let prompt_candidates = extract_prompt_candidates_from_request(request);
        if !prompt_candidates.is_empty() {
            let matcher = ScenarioMatcher::new(&self.scenarios);
            let mut best_distance = usize::MAX;
            let mut best_scenario = None;
            for prompt in &prompt_candidates {
                let Some(matched) = matcher.best_match(prompt) else {
                    continue;
                };
                if matched.distance < best_distance {
                    best_distance = matched.distance;
                    best_scenario = Some(matched.scenario);
                }
            }
            if let Some(scenario) = best_scenario {
                return Ok(scenario);
            }
        }

        // Fall back to the first scenario
        Ok(&self.scenarios[0].scenario)
    }
}

fn scenario_session_key(session_id: &str, role: Option<&str>) -> String {
    role.map(|role| format!("{session_id}::{role}"))
        .unwrap_or_else(|| session_id.to_string())
}

/// The remote compaction (EP16) `request` performs: the test server stamps the
/// v1 endpoint on [`crate::compaction::REQUEST_ENDPOINT_HEADER`], and a v2
/// compaction is recognisable from its body.
fn request_remote_compaction(
    request: &ProxyRequest,
) -> Option<crate::compaction::RemoteCompaction> {
    crate::compaction::remote_compaction(
        request
            .headers
            .get(crate::compaction::REQUEST_ENDPOINT_HEADER)
            .map(String::as_str),
        &request.payload,
    )
}

/// The scenario's compaction role, if it declares one (`compaction: true`).
/// Roles are a map, so a scenario declaring several gets a deterministic one:
/// the first by name.
fn compaction_role_name(scenario: &Scenario) -> Option<&str> {
    let roles = scenario.server.as_ref()?.roles.as_ref()?;
    let mut names: Vec<&String> = roles
        .iter()
        .filter(|(_, config)| config.is_compaction_role())
        .map(|(name, _)| name)
        .collect();
    names.sort();
    names.first().map(|name| name.as_str())
}

/// Whether `role` (possibly an instance name) is declared `compaction: true`.
fn scenario_role_is_compaction(scenario: &Scenario, role: &str) -> bool {
    scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get(role_base_name(role)))
        .is_some_and(|config| config.is_compaction_role())
}

/// A scripted OpenAI Responses stream ending in `response.failed` instead of
/// `response.completed`: the provider's shape for a failure inside a `200`
/// stream (see `codex-rs/codex-api/src/sse/responses_error.rs`, which
/// classifies it by `response.error.code` and reads a retry delay from
/// `response.error.headers`).
///
/// The output scripted before the error reaches the client first as deltas,
/// and the failure interrupts it: every `*.done` event (output text, content
/// part, output item) and the terminal `response.completed` are dropped, as
/// is the `[DONE]` marker, because the failure ends the stream.
fn responses_stream_failed_instead_of_completed(sse: &str, error: &ErrorData) -> String {
    let mut out = String::with_capacity(sse.len() + 256);
    let mut envelope = json!({"object": "response", "status": "failed", "output": []});
    let mut next_sequence = 0u64;
    for event in sse.split_inclusive("\n\n") {
        let data = event.lines().find_map(|line| line.strip_prefix("data: "));
        if data == Some("[DONE]") {
            continue;
        }
        let parsed = data.and_then(|data| serde_json::from_str::<JsonValue>(data).ok());
        let kind = parsed.as_ref().and_then(|value| value.get("type")).and_then(JsonValue::as_str);
        // The failure interrupts the output it follows: the deltas were sent,
        // but no part or item is ever completed (nor the response).
        if kind.is_some_and(|kind| kind == "response.completed" || kind.ends_with(".done")) {
            continue;
        }
        if kind == Some("response.created") {
            if let Some(response) = parsed.as_ref().and_then(|value| value.get("response")) {
                for key in ["id", "created_at", "model"] {
                    if let Some(value) = response.get(key) {
                        envelope[key] = value.clone();
                    }
                }
            }
        }
        if let Some(sequence) = parsed
            .as_ref()
            .and_then(|value| value.get("sequence_number"))
            .and_then(JsonValue::as_u64)
        {
            next_sequence = sequence + 1;
        }
        out.push_str(event);
    }
    let mut failure = json!({
        "type": error.error_type,
        "code": error.code.clone().unwrap_or_else(|| error.error_type.clone()),
        "message": error.message,
    });
    if let Some(seconds) = error.retry_after_seconds {
        failure["headers"] = json!({"retry-after": seconds.to_string()});
    }
    envelope["error"] = failure;
    let failed = json!({
        "type": "response.failed",
        "sequence_number": next_sequence,
        "response": envelope,
    });
    out.push_str(&format!("event: response.failed\ndata: {failed}\n\n"));
    out
}

/// A mock provider's answer to a remote compaction (EP16): one `compaction`
/// output item carrying `text` as its opaque `encrypted_content`.
///
/// - v1 (`/responses/compact`) is unary: `{"output": [item]}`
///   (`codex-rs/codex-api/src/endpoint/compact.rs`, `CompactHistoryResponse`).
/// - v2 (a `compaction_trigger` turn) is an ordinary Responses stream whose only
///   output item is the compaction, then `response.completed` with the usage
///   (`codex-rs/core/src/compact_remote_v2.rs`, `collect_compaction_output`,
///   which requires exactly one compaction item and a completed response).
fn remote_compaction_response(
    kind: crate::compaction::RemoteCompaction,
    text: &str,
    usage: Option<&TokenUsage>,
    streaming: bool,
) -> ProxyResponse {
    use crate::compaction::{RemoteCompaction, compaction_output_item};

    let item = compaction_output_item(&format!("cmp_{}", Uuid::new_v4().simple()), text);
    let (input_tokens, output_tokens, total_tokens) = usage_counts(usage, DEFAULT_USAGE);
    let mut usage_json = json!({
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "total_tokens": total_tokens,
    });
    apply_scripted_cache_usage(&mut usage_json, usage, UsageWire::OpenAi);
    let response_id = format!("resp_{}", Uuid::new_v4().simple());
    let response_object = json!({
        "id": &response_id,
        "object": "response",
        "created_at": Utc::now().timestamp(),
        "model": "gpt-4o",
        "status": "completed",
        "output": [item.clone()],
        "usage": usage_json,
    });
    let json_response = |payload: JsonValue| ProxyResponse {
        status: 200,
        payload,
        headers: HashMap::new(),
        sse_data: None,
        serving_credential_account: None,
        provider_original: None,
        spend_signals: Vec::new(),
        rate_limit_absorbed: None,
        overload_delivery: None,
    };
    match (kind, streaming) {
        (RemoteCompaction::CompactEndpoint, _) => json_response(json!({"output": [item]})),
        (RemoteCompaction::CompactionTrigger, false) => json_response(response_object),
        (RemoteCompaction::CompactionTrigger, true) => {
            let mut in_progress = response_object.clone();
            in_progress["status"] = json!("in_progress");
            in_progress["output"] = json!([]);
            in_progress.as_object_mut().map(|object| object.remove("usage"));
            let events = [
                (
                    "response.created",
                    json!({"type": "response.created", "response": in_progress}),
                ),
                (
                    "response.output_item.added",
                    json!({"type": "response.output_item.added", "output_index": 0, "item": item}),
                ),
                (
                    "response.output_item.done",
                    json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
                ),
                (
                    "response.completed",
                    json!({"type": "response.completed", "response": response_object}),
                ),
            ];
            let mut sse_data = events
                .iter()
                .enumerate()
                .map(|(sequence_number, (name, event))| {
                    let mut event = event.clone();
                    event["sequence_number"] = json!(sequence_number);
                    event["response_id"] = json!(&response_id);
                    format!("event: {name}\ndata: {event}\n\n")
                })
                .collect::<String>();
            sse_data.push_str("data: [DONE]\n\n");
            ProxyResponse {
                status: 200,
                payload: JsonValue::Null,
                headers: HashMap::from([
                    ("content-type".to_string(), "text/event-stream".to_string()),
                    ("cache-control".to_string(), "no-cache".to_string()),
                ]),
                sse_data: Some(sse_data),
                serving_credential_account: None,
                provider_original: None,
                spend_signals: Vec::new(),
                rate_limit_absorbed: None,
                overload_delivery: None,
            }
        }
    }
}

/// What the agent is currently expecting based on conversation history
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentExpectation {
    /// Agent expects tool execution results (after assistant message with tool calls)
    ToolResults,
    /// Agent expects user input (after assistant message without tool calls)
    UserInput,
    /// Agent expects assistant response (after user message)
    AssistantResponse,
    /// Agent expects next response (after tool result - could be assistant or user)
    NextResponse,
}

/// Tool call generated from scenario events
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: HashMap<String, serde_yaml::Value>,
}

#[derive(Debug, Default)]
struct AggregatedResponse {
    assistant_text: String,
    tool_calls: Vec<ToolCall>,
    thinking_steps: Vec<ThinkingStep>,
    /// What the scenario said this turn cost, when it said anything.
    usage: Option<TokenUsage>,
    /// The longest `hold` the response's elements declare, in milliseconds.
    hold_ms: Option<u64>,
}

/// The `usage` a response carries when the scenario does not script one.
///
/// These are the literals the response builders used to hardcode, kept as the
/// DEFAULT rather than removed: every scenario written before token usage was a
/// directive keeps producing exactly the wire bytes it did.
const DEFAULT_USAGE: (u32, u32) = (100, 50);

/// The `usage` a STREAMED Anthropic `message_delta` carries by default.
///
/// Anthropic reports cumulative output on the delta, and the previous literal
/// here was 150 rather than the 50 on `message_start`. Preserved so an existing
/// scenario's stream is byte-identical.
const DEFAULT_STREAM_DELTA_USAGE: (u32, u32) = (100, 150);

/// The three counts to put on the wire for `usage`.
fn usage_counts(usage: Option<&TokenUsage>, defaults: (u32, u32)) -> (u32, u32, u32) {
    usage.copied().unwrap_or_default().resolved(defaults)
}

/// The wire dialect a scripted usage object is folded into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageWire {
    /// Anthropic Messages: cache reads and writes are reported BESIDE
    /// `input_tokens`, writes split by lifetime under `cache_creation`.
    Anthropic,
    /// OpenAI Chat Completions and Responses: cache reads and writes are
    /// INCLUDED in the input count and itemised in its details object.
    OpenAi,
}

/// Fold a scripted turn's prompt-cache counts into a usage object (EP14).
///
/// A scenario states UNCACHED input in `inputTokens`; here each dialect gets
/// its own convention, so the same scripted turn reads the same through every
/// provider format (`specs/Scenario-Format.md` § "Token usage"). A turn that
/// states no cache field leaves the object untouched, byte for byte — every
/// scenario written before EP14 keeps its wire output.
///
/// - Anthropic: `cache_read_input_tokens`, `cache_creation_input_tokens` and,
///   when the scenario split writes by tier, `cache_creation.ephemeral_5m_input_tokens`
///   / `ephemeral_1h_input_tokens`
///   (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>).
/// - OpenAI: every input/total count present grows by reads + writes, and the
///   details object of each input count carries `cached_tokens` and
///   `cache_write_tokens`
///   (<https://developers.openai.com/api/docs/guides/prompt-caching>).
fn apply_scripted_cache_usage(
    usage_object: &mut JsonValue,
    usage: Option<&TokenUsage>,
    wire: UsageWire,
) {
    let Some(cache) = usage.and_then(TokenUsage::cache) else {
        return;
    };
    let Some(object) = usage_object.as_object_mut() else {
        return;
    };
    match wire {
        UsageWire::Anthropic => {
            object.insert("cache_read_input_tokens".to_string(), json!(cache.read));
            object.insert(
                "cache_creation_input_tokens".to_string(),
                json!(cache.write),
            );
            if cache.tiered {
                object.insert(
                    "cache_creation".to_string(),
                    json!({
                        "ephemeral_5m_input_tokens": cache.write_5m,
                        "ephemeral_1h_input_tokens": cache.write_1h,
                    }),
                );
            }
        }
        UsageWire::OpenAi => {
            let cached_input = u64::from(cache.read) + u64::from(cache.write);
            for (count, details) in [
                ("prompt_tokens", "prompt_tokens_details"),
                ("input_tokens", "input_tokens_details"),
            ] {
                let Some(current) = object.get(count).and_then(JsonValue::as_u64) else {
                    continue;
                };
                object.insert(count.to_string(), json!(current + cached_input));
                let entry = object.entry(details.to_string()).or_insert_with(|| json!({}));
                if let Some(details) = entry.as_object_mut() {
                    details.insert("cached_tokens".to_string(), json!(cache.read));
                    details.insert("cache_write_tokens".to_string(), json!(cache.write));
                }
            }
            if let Some(total) = object.get("total_tokens").and_then(JsonValue::as_u64) {
                object.insert("total_tokens".to_string(), json!(total + cached_input));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UtilityRequestKind {
    Title,
    SessionTitleTool,
    /// A title request whose response must be a JSON object, because the
    /// request pins a strict `json_schema` output format (Codex's task title).
    StructuredTitle,
    Summary,
    ContinuationPrompt,
    Classification,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestTextMessage {
    role: String,
    text: String,
}

/// Response part collected from timeline events
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum ResponsePart {
    Think(Vec<ThinkingStep>),
    ToolUse(ToolUseData),
    ToolResult(ToolResultData),
    FileEdit(AgentEditsData),
    Assistant(Vec<AssistantStep>),
    /// What the scenario says this turn cost.
    Usage(TokenUsage),
    /// How long to hold this response before it is delivered, in milliseconds.
    Hold(u64),
}

/// Map the proxy's [`tool_profiles::AgentSoftware`] onto the capability
/// registry's [`ah_scenario_format::agent_question::QuestionAgent`] axis, so a
/// scenario `agentQuestion` can be scripted as the agent's *genuine*
/// question-tool call (Agent-Question-Automation **M10**).
///
/// Returns `None` for agent families the question-capability registry does not
/// describe.
fn question_agent_for(
    agent: tool_profiles::AgentSoftware,
) -> Option<ah_scenario_format::agent_question::QuestionAgent> {
    use ah_scenario_format::agent_question::QuestionAgent;
    use tool_profiles::AgentSoftware;
    Some(match agent {
        AgentSoftware::Codex => QuestionAgent::Codex,
        AgentSoftware::Claude => QuestionAgent::Claude,
        AgentSoftware::Gemini => QuestionAgent::Gemini,
        AgentSoftware::Grok => QuestionAgent::Grok,
        AgentSoftware::Opencode => QuestionAgent::OpenCode,
        // Qwen Code is a Gemini-CLI fork with the Gemini-lineage `ask_user`
        // surface (tracked; fixtures pending) — it maps to a genuine question
        // agent. Copilot/Cursor/Amp/Goose have no captured genuine question tool
        // (approval gates only), so they resolve to None here.
        AgentSoftware::Qwen => QuestionAgent::Qwen,
        AgentSoftware::AntiGravity => QuestionAgent::AntiGravity,
        // ZCode's genuine AskUserQuestion (Claude Code's schema).
        AgentSoftware::Zcode => QuestionAgent::Zcode,
        AgentSoftware::MinimaxCode => QuestionAgent::MinimaxCode,
        _ => return None,
    })
}

/// Shape a scenario `agentQuestion` into the agent's *genuine* question-tool
/// call as a [`ToolUseData`] the proxy can emit like any other scripted tool
/// call (Agent-Question-Automation **M10**).
///
/// This is the mock-LLM-proxy scripting seam for a genuine agent-initiated
/// question: given the agent-agnostic [`AgentQuestionData`] event, it reuses the
/// no-substitution shaper
/// [`ah_scenario_format::agent_question::build_tool_call`] to produce the exact
/// per-agent tool-input JSON (e.g. Codex `request_user_input`'s `questions`
/// array, matching the captured schema) and wraps it in a `ToolUseData` named
/// after the genuine tool. The proxy then emits it through the SAME
/// `map_tool_call_for_declared` → API-response path used for `exec_command`,
/// `AskUserQuestion`, etc.
///
/// Returns `None` when the agent family has no genuine question tool in the
/// capability registry (e.g. Copilot), so the scenario author's `agentQuestion`
/// is simply not scripted for that agent rather than being silently substituted.
fn question_tool_use_for(
    agent: tool_profiles::AgentSoftware,
    version: Option<&str>,
    mode: ah_scenario_format::agent_question::AgentMode,
    transport: ah_scenario_format::agent_question::QuestionTransport,
    event: &ah_scenario_format::AgentQuestionData,
) -> Option<ToolUseData> {
    use ah_scenario_format::agent_question::{
        QuestionMechanism, QuestionValidity, build_tool_call, classify,
    };

    let question_agent = question_agent_for(agent)?;
    // Only script cells the capability registry says are genuinely reachable for
    // this exact version/mode/transport. This prevents impossible ACP cells
    // (for example Codex request_user_input over codex-acp, or Claude ACP builds
    // that omit AskUserQuestion) from being silently emitted as model tool calls.
    let validity = classify(event, question_agent, version, mode, transport);
    if !matches!(
        validity,
        QuestionValidity::Supported {
            mechanism: QuestionMechanism::QuestionTool { .. }
        }
    ) {
        return None;
    }

    let call = build_tool_call(question_agent, event);

    // `build_tool_call` produces `{ "questions": [ ... ] }` (or the per-agent
    // equivalent) as JSON; flatten the top-level object into the scenario
    // `args` map (serde_yaml values) the proxy tool mapper consumes.
    let mut args = HashMap::new();
    if let serde_json::Value::Object(obj) = &call.input {
        for (key, value) in obj {
            let yaml = serde_yaml::to_value(value).ok()?;
            args.insert(key.clone(), yaml);
        }
    }

    Some(ToolUseData {
        tool_name: call.tool_name.to_string(),
        args,
        tool_call_id: event.questions.first().and_then(|q| q.id.clone()),
        progress: None,
        result: None,
        status: None,
        tool_execution: None,
        meta: None,
        verbatim: false,
        capture: None,
    })
}

/// How an `error` step answers one request ([`ScenarioSession::error_step_answer`]).
enum ErrorStepAnswer {
    /// Answer with the error and advance past the step.
    Once,
    /// Answer with the error and stay on the step: its `repeatForMs` window
    /// is open.
    Repeat,
    /// The step's window has passed: advance and answer with the next step.
    WindowPassed,
}

/// Active scenario session
#[derive(Debug, Clone)]
pub struct ScenarioSession {
    pub session_id: String,
    pub current_event_index: usize,
    /// Number of requests served for this session. Used to detect infinite loops
    /// where an agent keeps sending requests after the scenario is exhausted.
    pub requests_served: usize,
    /// The repeating `error` step ([`ErrorData::repeat_for_ms`]) answering
    /// this session: its timeline index and when it first matched. Cleared
    /// when the window passes and the timeline advances past it.
    error_repeat: Option<(usize, std::time::Instant)>,
    /// Requests answered by a repeating `error` step after its first match.
    /// They are not progress through the timeline, so the runaway-session
    /// guard does not count them.
    repeated_error_answers: usize,
    pub start_time: std::time::Instant,
    pub tool_profiles: Arc<tool_profiles::ToolProfiles>,
    pub agent_type: tool_profiles::AgentSoftware,
    /// Configured agent version for capability decisions. The question-tool
    /// registry is version-aware, and ACP wrappers can differ from native CLIs.
    pub agent_version: String,
    /// Tool names the connected agent declared in its most recent API request.
    ///
    /// This is the ground truth used to reconcile the static per-family tool
    /// profile against the actual agent build/platform: when the profile's
    /// native tool name has drifted (e.g. Claude `Bash`→`PowerShell` on
    /// Windows, Codex `exec_command`→`shell_command` in codex 0.131), the
    /// proxy emits the alias the agent actually advertised. Empty until the
    /// first tool-bearing request is observed (then reconciliation is a no-op).
    pub declared_tools: tool_profiles::DeclaredTools,
    /// Names declared with the Responses API's `type: "custom"` shape. These
    /// calls carry raw text input instead of JSON arguments.
    declared_custom_tools: HashSet<String>,
    pub scenario_started: bool,
    /// Track if this session was loaded (vs newly created)
    /// When true, skip historical events before sessionStart boundary
    pub session_loaded: bool,
    /// Backend API style for cross-style translation testing
    /// When specified, the mock will respond in this format instead of client_format
    pub backend_style: Option<crate::converters::ApiFormat>,
    /// Role identifier for multi-role scenarios (from X-AH-E2E-Role header).
    /// When set, timeline events tagged for other roles are skipped.
    pub role: Option<String>,
    /// Agent ids returned by earlier spawn-agent tool results, keyed by the
    /// spawn tool call id that produced them.
    pub spawn_agent_ids: HashMap<String, String>,
    /// The remote compaction (EP16) the request being answered performs, set
    /// per request by [`Self::process_request`] when this session's role is a
    /// compaction role. While set, the Responses reply is shaped as a
    /// `compaction` item instead of an assistant message.
    remote_compaction: Option<crate::compaction::RemoteCompaction>,
    /// The `capture` entries of the scenario this session plays, compiled once
    /// on its first request (Scenario-Format.md, `agentToolUse.capture`).
    capture_specs: Option<Arc<HashMap<String, CaptureSpec>>>,
    /// The test server's variables file (`--scenario-vars`), read by
    /// `${var:…}` each time a response that uses it is served.
    pub vars_file: Option<PathBuf>,
    /// The `hold` of the response this session assembled last, taken by the
    /// player after each request (Scenario-Format.md, `llmResponse` `hold`).
    pending_hold_ms: Option<u64>,
    /// Under `server.replayRetries`, each successful response by the digest
    /// of the conversation it answered, with its hold: a retry of that
    /// conversation is answered from here.
    answered_conversations: HashMap<String, (ProxyResponse, Option<u64>)>,
}

impl ScenarioSession {
    /// Create a new scenario session
    pub fn new(
        session_id: String,
        tool_profiles: Arc<tool_profiles::ToolProfiles>,
        agent_type: tool_profiles::AgentSoftware,
        agent_version: String,
        backend_style: Option<crate::converters::ApiFormat>,
    ) -> Self {
        Self {
            session_id,
            current_event_index: 0,
            requests_served: 0,
            error_repeat: None,
            repeated_error_answers: 0,
            start_time: std::time::Instant::now(),
            tool_profiles,
            agent_type,
            agent_version,
            declared_tools: tool_profiles::DeclaredTools::default(),
            declared_custom_tools: HashSet::new(),
            scenario_started: false,
            session_loaded: false,
            backend_style,
            role: None,
            spawn_agent_ids: HashMap::new(),
            remote_compaction: None,
            capture_specs: None,
            vars_file: None,
            pending_hold_ms: None,
            answered_conversations: HashMap::new(),
        }
    }

    /// The `hold` of the response assembled for the last request, if it had
    /// one; cleared by reading it.
    pub fn take_pending_hold(&mut self) -> Option<std::time::Duration> {
        self.pending_hold_ms
            .take()
            .filter(|ms| *ms > 0)
            .map(std::time::Duration::from_millis)
    }

    /// Substitute the runtime placeholders that read the live request or the
    /// variables file (`${prompt_between:…}`, `${capture:…}`, `${var:…}`).
    fn resolve_runtime(&self, text: &str, request: Option<&ProxyRequest>) -> Result<String> {
        let empty = HashMap::new();
        let captures = self.capture_specs.as_deref().unwrap_or(&empty);
        resolve_runtime_placeholders(text, request, captures, self.vars_file.as_deref())
    }

    /// Check if a tagged timeline event is visible to this session.
    ///
    /// Events without a role tag are visible to all sessions.
    /// Events with a role tag are only visible to sessions with matching role.
    ///
    /// A role INSTANCE (`explore#style=Minimalist`) sees the timeline its
    /// DECLARATION was tagged with: one role definition serves N siblings, so
    /// the events are written once and each instance walks them on its own
    /// cursor.
    fn event_visible(&self, tagged: &ah_scenario_format::TaggedTimelineEvent) -> bool {
        match (&tagged.role, &self.role) {
            (None, _) => true,
            (Some(event_role), Some(session_role)) => {
                event_role == session_role || event_role == role_base_name(session_role)
            }
            (Some(_), None) => false,
        }
    }

    /// Substitute this role instance's `${match:…}` captures into `text`.
    ///
    /// One role definition serves N siblings, so its scripted turns have to be
    /// able to name the sibling they are answering for. An unknown capture is an
    /// ERROR rather than a silent pass-through: a scenario that names a capture
    /// its predicate does not declare is a typo, and quietly writing
    /// `${match:styl}` into a file the loop then reads is a failure with no
    /// explanation attached — the same reasoning as `${prompt_between:…}`.
    /// The scan itself lives in `ah_scenario_format` next to the MATCHER that
    /// produced these captures; only the diagnostics are this crate's.
    fn resolve_match_captures(&self, text: &str) -> Result<String> {
        let captures = self.role.as_deref().map(role_instance_captures).unwrap_or_default();
        ah_scenario_format::substitute_match_captures(text, |name| {
            captures.get(name).cloned()
        })
        .map_err(|error| match error {
            ah_scenario_format::MatchCaptureError::Unterminated => Error::ScenarioAuthoring {
                message: format!("unterminated `${{match:…}}` placeholder in {text}"),
            },
            ah_scenario_format::MatchCaptureError::UnknownCapture(name) => {
                Error::ScenarioAuthoring {
                    message: format!(
                        "role {:?} has no `${{match:{name}}}` capture; the role's `promptContains` \
                         must declare it. Captured: {captures:?}",
                        self.role.as_deref().unwrap_or("<unnamed>")
                    ),
                }
            }
        })
    }

    /// Every scenario placeholder a response body can carry, in one place.
    fn resolve_response_placeholders(
        &self,
        text: &str,
        request: Option<&ProxyRequest>,
    ) -> Result<String> {
        self.resolve_runtime(&self.resolve_match_captures(text)?, request)
    }

    fn question_tool_use_for(
        &self,
        scenario: &Scenario,
        event: &ah_scenario_format::AgentQuestionData,
    ) -> Option<ToolUseData> {
        let (mode, transport) = self.question_classification_axes(scenario);
        question_tool_use_for(
            self.agent_type,
            Some(self.agent_version.as_str()),
            mode,
            transport,
            event,
        )
    }

    /// Reconcile the capability registry against the LIVE agent, and fail
    /// LOUDLY in BOTH directions when the wire contradicts it.
    ///
    /// Run once per agent-facing turn, right after `declared_tools` is
    /// refreshed from the request. One preflight covers all THREE playback
    /// sites that consume an `agentQuestion` (`next_model_response_after_index`,
    /// `maybe_bundle_to_next_tool_use` and `collect_following_agent_actions`),
    /// two of which return a bare `usize` and have no way to report an error of
    /// their own.
    ///
    /// **Under-claim.** `question_tool_use_for` returns a bare `None` for every
    /// invalid reason alike, and all three sites read that as "skip this
    /// event". For a genuinely inapplicable cell that is correct and must stay
    /// so: Codex `request_user_input` outside Plan mode, an ACP build whose
    /// adapter never surfaces the round-trip, a question shape the tool cannot
    /// express. Each of those is the registry stating a KNOWN fact about a tool
    /// it knows exists. `UnknownAgentVersion` / `NoGenuineQuestionTool` /
    /// `ApprovalGateOnly` say something else — the registry does not know this
    /// build can ask anything, or claims it cannot — so when `declared_tools`
    /// carries the family's question tool, the wire refutes it.
    ///
    /// **Over-claim.** The mirror case matters just as much, and it is the
    /// reason this is a reconciliation rather than a one-way check. The
    /// registry resolves a version to the newest change point at or below it,
    /// and the archive behind that change point was captured under ONE driver
    /// surface: every committed Claude archive is a `cc_entrypoint=sdk-cli`
    /// capture, while the native-TUI path drives `cc_entrypoint=cli`. That axis
    /// is not in the version string, so no amount of version-axis resolution
    /// can decide it. A capability asserted from a foreign-entrypoint capture
    /// would otherwise be applied in silence — strictly worse than the hole it
    /// replaced, because a wrong mapping says nothing while a missing one at
    /// least fails closed. So when the registry says Supported and a
    /// tool-bearing live request declares NONE of the family's question tools,
    /// that turn is refused too.
    fn assert_scripted_questions_are_scriptable(&self, scenario: &Scenario) -> Result<()> {
        use ah_scenario_format::TimelineEvent;
        use ah_scenario_format::agent_question::{
            InvalidReason, QuestionMechanism, QuestionValidity, classify,
            genuine_question_tool_names,
        };

        let Some(question_agent) = question_agent_for(self.agent_type) else {
            return Ok(());
        };
        let questions: Vec<&ah_scenario_format::AgentQuestionData> = scenario
            .timeline
            .iter()
            .filter(|tagged| self.event_visible(tagged))
            .filter_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question),
                _ => None,
            })
            .collect();
        if questions.is_empty() {
            return Ok(());
        }
        // With no tool-bearing request observed yet there is no live evidence to
        // reconcile against, and a question-less family has no claim to refute.
        let family: Vec<&'static str> = genuine_question_tool_names(question_agent).collect();
        if self.declared_tools.is_empty() || family.is_empty() {
            return Ok(());
        }
        let declared: Vec<&'static str> = family
            .iter()
            .copied()
            .filter(|tool| self.declared_tools.contains(tool))
            .collect();

        let (mode, transport) = self.question_classification_axes(scenario);
        for agent_question in questions {
            let validity = classify(
                agent_question,
                question_agent,
                Some(self.agent_version.as_str()),
                mode,
                transport,
            );
            match &validity {
                // Under-claim: the registry does not know this build can ask.
                QuestionValidity::Invalid { reason }
                    if !declared.is_empty()
                        && matches!(
                            reason,
                            InvalidReason::UnknownAgentVersion { .. }
                                | InvalidReason::NoGenuineQuestionTool { .. }
                                | InvalidReason::ApprovalGateOnly { .. }
                        ) =>
                {
                    return Err(Error::Scenario {
                        message: format!(
                            "capability registry refuses to script an agentQuestion for {agent} \
                             {version}, but the live request declares {declared:?}. Reason: \
                             {reason}. The agent can genuinely ask this question, so dropping \
                             the event would make the scenario silently proceed as if it never \
                             asked. Either record the capability in \
                             crates/ah-scenario-format/src/agent_question/capabilities.rs (the \
                             entry governing {version} on the {transport:?} transport), or — if \
                             the version above is not a real build id — pass the detected \
                             version to the proxy with `--agent-version`.",
                            agent = question_agent.label(),
                            version = self.agent_version,
                            reason = reason.describe(),
                        ),
                    });
                }
                // Over-claim: the registry promises a tool this build does not
                // advertise. Emitting the call anyway would have the agent
                // reject an unknown tool mid-turn, far from the cause.
                QuestionValidity::Supported {
                    mechanism: QuestionMechanism::QuestionTool { tool_name },
                } if declared.is_empty() => {
                    return Err(Error::Scenario {
                        message: format!(
                            "capability registry claims {agent} {version} can ask via \
                             `{tool_name}`, but the live request declares none of {family:?} — \
                             it advertised {count} other tool(s). Scripting the call anyway \
                             would hand the agent a tool it does not have. The descriptor \
                             governing {version} in \
                             crates/ah-scenario-format/src/agent_question/capabilities.rs is \
                             wrong for the surface being driven; note that the committed \
                             archives it is grounded in may have been captured under a \
                             DIFFERENT driver entrypoint than this session uses.",
                            agent = question_agent.label(),
                            version = self.agent_version,
                            count = self.declared_tools.names().count(),
                        ),
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The `(mode, transport)` axes `classify` is evaluated on for THIS session.
    ///
    /// Transport: the native CLI surface unless this is an ACP-wrapper build
    /// (e.g. codex-acp), which the capability model records as NOT surfacing
    /// Codex `request_user_input`. Without this, a native-TUI agent (the
    /// Agent-Question-Automation M12 path) would be classified over `Acp` and
    /// its genuine question tool would never be scripted.
    ///
    /// Mode: Plan when the scenario drives THIS agent into plan mode via an
    /// `enterPlanMode`/`enterMode` event (Agent-Capability-Model CM0). Codex
    /// `request_user_input` is plan-mode-only, so without honoring the
    /// scenario's mode transition `classify` would return
    /// `Invalid{PlanModeRequired}` and no tool call would be emitted.
    fn question_classification_axes(
        &self,
        scenario: &Scenario,
    ) -> (
        ah_scenario_format::agent_question::AgentMode,
        ah_scenario_format::agent_question::QuestionTransport,
    ) {
        use ah_scenario_format::agent_question::{AgentMode, QuestionTransport};

        let transport = if self.agent_version.to_ascii_lowercase().contains("acp") {
            QuestionTransport::Acp
        } else {
            QuestionTransport::Native
        };
        let mode = if self.scenario_drives_plan_mode(scenario) {
            AgentMode::Plan
        } else {
            AgentMode::Default
        };
        (mode, transport)
    }

    /// Whether the scenario drives THIS agent into plan mode via an
    /// `enterPlanMode`/`enterMode` timeline event, resolved through the
    /// capability model (Agent-Capability-Model CM0 `EnterModeData::dispatch`).
    fn scenario_drives_plan_mode(&self, scenario: &Scenario) -> bool {
        use ah_scenario_format::{EnterModeDispatch, TimelineEvent};

        let Some(question_agent) = question_agent_for(self.agent_type) else {
            return false;
        };
        let version = Some(self.agent_version.as_str());
        scenario.timeline.iter().any(|tagged| {
            let (data, is_plan_sugar) = match &tagged.event {
                TimelineEvent::EnterPlanMode {
                    enter_plan_mode, ..
                } => (enter_plan_mode, true),
                TimelineEvent::EnterMode { enter_mode, .. } => (enter_mode, false),
                _ => return false,
            };
            matches!(
                data.dispatch(is_plan_sugar, question_agent, version),
                EnterModeDispatch::Drive { .. }
            )
        })
    }

    /// Get the effective response format for mock responses
    /// For cross-style translation testing, use backend_style if specified,
    /// otherwise use client_format (no translation needed)
    fn get_response_format(
        &self,
        client_format: crate::converters::ApiFormat,
    ) -> crate::converters::ApiFormat {
        self.backend_style.unwrap_or(client_format)
    }

    fn remember_spawn_agent_outputs(&mut self, request: &ProxyRequest) {
        let Some(items) = request
            .payload
            .get("input")
            .and_then(|items| items.as_array())
            .or_else(|| request.payload.get("messages").and_then(|items| items.as_array()))
        else {
            return;
        };

        for item in items {
            let Some(call_id) = item
                .get("call_id")
                .or_else(|| item.get("tool_call_id"))
                .and_then(|value| value.as_str())
            else {
                continue;
            };
            let Some(agent_id) = item
                .get("output")
                .or_else(|| item.get("content"))
                .and_then(spawn_agent_id_from_output)
            else {
                continue;
            };
            self.spawn_agent_ids.insert(call_id.to_string(), agent_id);
        }
    }

    /// Process a request using the scenario timeline (equivalent to Python server.py algorithm)
    pub async fn process_request(
        &mut self,
        request: &ProxyRequest,
        scenario: &Scenario,
    ) -> Result<ProxyResponse> {
        self.pending_hold_ms = None;
        if self.capture_specs.is_none() {
            self.capture_specs = Some(Arc::new(collect_capture_specs(scenario)?));
        }
        // `server.replayRetries` (Scenario-Format.md): a client sends a request
        // again, byte for byte, when it lost the answer (a timeout, a dropped
        // connection). Answering the retry from the cursor would hand it the
        // NEXT turn and lose the one it asked for, which the agent then never
        // runs. So the same conversation gets the same answer.
        let replay_key = scenario
            .server
            .as_ref()
            .and_then(|server| server.replay_retries)
            .unwrap_or(false)
            .then(|| request_conversation_digest(request));
        if let Some((response, hold)) =
            replay_key.as_ref().and_then(|key| self.answered_conversations.get(key))
        {
            tracing::info!(session = %self.session_id, "answering a retried request with its earlier answer");
            self.pending_hold_ms = *hold;
            return Ok(response.clone());
        }
        // A runtime placeholder whose value does not exist yet (Scenario-Format.md
        // "Runtime Placeholders") is detected while the response is assembled,
        // after the cursor has already moved past the events it consumes. The
        // turn has not been served, so the cursor and the request count go back
        // to where they were and the agent's retry is answered with the same
        // turn once the value exists.
        let cursor = self.current_event_index;
        let served = self.requests_served;
        match self.process_request_inner(request, scenario).await {
            Err(Error::ScenarioPending { message }) => {
                self.current_event_index = cursor;
                self.requests_served = served;
                self.pending_hold_ms = None;
                tracing::info!(
                    session = %self.session_id,
                    cursor,
                    "scenario turn pending, answering with a retryable error: {message}"
                );
                self.generate_error_response(
                    ErrorData {
                        error_type: "api_error".to_string(),
                        status_code: Some(503),
                        message: format!("scenario value pending: {message}"),
                        details: None,
                        retry_after_seconds: Some(1),
                        code: None,
                        in_stream: false,
                        repeat_for_ms: None,
                    },
                    self.get_response_format(request.client_format),
                )
            }
            Ok(response) => {
                if let Some(key) = replay_key.filter(|_| (200..300).contains(&response.status)) {
                    self.answered_conversations
                        .insert(key, (response.clone(), self.pending_hold_ms));
                }
                Ok(response)
            }
            other => other,
        }
    }

    async fn process_request_inner(
        &mut self,
        request: &ProxyRequest,
        scenario: &Scenario,
    ) -> Result<ProxyResponse> {
        let response_format = self.get_response_format(request.client_format);

        // A Muse reminder child is answered before anything else: its request
        // declares only `submit_reminder_decision`, so letting it reach the
        // code below would replace the main agent's declared tools (which
        // reconcile every later scripted call) and consume a scripted turn.
        if self.agent_type == tool_profiles::AgentSoftware::Muse {
            if let Some(args) = muse_reminder_decision_args(&request.payload) {
                tracing::info!(
                    session = %self.session_id,
                    "answered a Muse reminder child with decision \"none\""
                );
                return self.generate_synthetic_tool_response(
                    MUSE_REMINDER_DECISION_TOOL,
                    args,
                    response_format,
                    request.streaming,
                );
            }
        }

        self.remember_spawn_agent_outputs(request);

        // Capture the tool names the agent declared in this request. This is
        // the ground truth used to reconcile the static per-family tool
        // profile against the actual agent build/platform when emitting
        // tool calls (see `tool_profiles::ToolProfiles::reconcile_tool_name`).
        // Keep the previously observed set if this request carries no tools
        // array (e.g. a utility/title request) so reconciliation context is
        // not lost between turns.
        let observed_tools = tool_profiles::DeclaredTools::from_request_payload(&request.payload);
        let observed_tools_present = !observed_tools.is_empty();
        if observed_tools_present {
            self.declared_tools = observed_tools;
            self.declared_custom_tools = declared_custom_tool_names(&request.payload);
        }

        // A compaction role (EP16) answers the agent's summarisation of its own
        // conversation, which the utility classifier would otherwise answer
        // itself; its remote compactions are shaped as `compaction` items.
        let compaction_role = self
            .role
            .as_deref()
            .is_some_and(|role| scenario_role_is_compaction(scenario, role));
        self.remote_compaction = if compaction_role {
            request_remote_compaction(request)
        } else {
            None
        };

        if !compaction_role {
            if let Some(kind) = self.classify_non_user_facing_utility_request(request) {
                return self.generate_utility_response(kind, response_format, request.streaming);
            }
        }

        // Tripwire, not a heuristic. A session that has already shown its tool
        // catalog and then sends a tool-less request is almost always doing
        // housekeeping (titling, summarizing, classifying). If no classifier
        // claimed it, it is about to consume a scripted turn, and the symptom
        // will appear on a LATER request as "scenario exhausted" or an empty
        // agent message. Name it here, where the cause is. Deliberately NOT a
        // "tool-less means utility" rule: each side request earns its own
        // evidence-keyed classifier.
        if !observed_tools_present && !self.declared_tools.is_empty() {
            tracing::warn!(
                session = %self.session_id,
                agent = ?self.agent_type,
                version = %self.agent_version,
                "unclassified tool-less request is advancing scenario playback in a session \
                 that already declared tools; if the agent later reports an empty response, \
                 this request consumed its scripted turn"
            );
        }

        // A scripted question the LIVE agent demonstrably CAN ask must never be
        // dropped in silence. Checked here, once per agent-facing turn, because
        // this is where `declared_tools` has just been refreshed from the wire.
        self.assert_scripted_questions_are_scriptable(scenario)?;

        self.requests_served += 1;

        // Guard against infinite loops: if we've served far more requests than
        // the scenario has timeline events, the agent is stuck in a loop.
        // A reasonable limit is 3× the event count (for tool result round-trips)
        // plus a base of 10 for session setup, auth, etc.
        // Requests a repeating `error` step answered are an agent retrying
        // against a provider scripted to stay down, not a session stuck past
        // the end of its timeline.
        let max_requests = scenario.timeline.len() * 3 + 10;
        if self.requests_served.saturating_sub(self.repeated_error_answers) > max_requests {
            return Err(Error::Scenario {
                message: format!(
                    "Scenario exhausted: {} requests served for {} timeline events (session {})",
                    self.requests_served,
                    scenario.timeline.len(),
                    self.session_id,
                ),
            });
        }

        // A compaction role (EP16) answers each compaction routed to it with
        // its next scripted `llmResponse`, in order. A compaction is not a turn:
        // it has no user input of its own to match (a remote one sent over the
        // Responses WebSocket carries only its `compaction_trigger`), so the
        // conversation-shaped matching below does not apply.
        if compaction_role {
            self.scenario_started = true;
            return self.find_next_sequential_response(
                scenario,
                Some(request),
                response_format,
                request.streaming,
            );
        }

        // Check if this is an explicit session load request. Many scenarios
        // contain a sessionStart boundary after the first user input, so a
        // meaningful prompt must start normal playback instead of receiving a
        // synthetic load-session response.
        if !self.scenario_started {
            let has_session_boundary = scenario
                .timeline
                .iter()
                .any(|tagged| matches!(&tagged.event, TimelineEvent::SessionStart { .. }));

            if has_session_boundary && !self.is_meaningful_request(request) {
                // For session load scenarios, mark the session as loaded and return success
                self.scenario_started = true;
                self.session_loaded = true;
                // Return a successful session load response
                return self.generate_session_load_response(response_format, request.streaming);
            } else if !self.is_meaningful_request(request) {
                // Non-session-load scenario: return minimal response for non-meaningful requests
                return self.generate_minimal_response(response_format, request.streaming);
            } else {
                // This is the first meaningful request - start scenario playback
                self.scenario_started = true;
            }
        }

        // Analyze what the agent is currently expecting based on conversation history
        let expectation = self.analyze_agent_expectation(request)?;

        // Find the next appropriate scenario event based on agent expectation
        self.find_next_scenario_event(
            scenario,
            expectation,
            request,
            response_format,
            request.streaming,
        )
    }

    /// Find the next scenario event that matches the agent's current expectation
    fn find_next_scenario_event(
        &mut self,
        scenario: &Scenario,
        expectation: AgentExpectation,
        request: &ProxyRequest,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        match expectation {
            AgentExpectation::AssistantResponse => {
                // Agent sent a user message - try content-based matching first, then fall back to sequential
                match self.find_response_for_user_input(scenario, request, client_format, streaming)
                {
                    Ok(response) => Ok(response),
                    // An unplayable SCRIPT is never answered with silence: see
                    // `Error::ScenarioAuthoring`.
                    Err(error @ Error::ScenarioAuthoring { .. }) => Err(error),
                    // A pending runtime placeholder is answered by the caller.
                    Err(error @ Error::ScenarioPending { .. }) => Err(error),
                    Err(_) if !self.has_visible_user_inputs_at_or_after_cursor(scenario) => self
                        .find_next_sequential_response(
                            scenario,
                            Some(request),
                            client_format,
                            streaming,
                        ),
                    Err(_) => self.generate_minimal_response(client_format, streaming),
                }
            }
            AgentExpectation::NextResponse => {
                // Agent sent a tool result - try content-based matching first, then fall back to sequential
                if self.last_tool_result_indicates_incomplete_execution(request)? {
                    return Err(Error::Scenario {
                        message: "Tool result indicates the command is still running; refusing to advance scenario playback until the tool reaches a terminal result".to_string(),
                    });
                }
                if let Some(message) =
                    self.last_tool_result_rejects_successful_agent_tool_use(scenario, request)?
                {
                    return Err(Error::Scenario { message });
                }
                match self.find_response_for_tool_result(
                    scenario,
                    request,
                    client_format,
                    streaming,
                ) {
                    Ok(response) => Ok(response),
                    Err(error @ Error::ScenarioAuthoring { .. }) => Err(error),
                    // A pending runtime placeholder is answered by the caller.
                    Err(error @ Error::ScenarioPending { .. }) => Err(error),
                    Err(_) if self.last_consumed_visible_agent_action_was_edit(scenario) => self
                        .find_next_sequential_response(
                            scenario,
                            Some(request),
                            client_format,
                            streaming,
                        ),
                    Err(_) => self.generate_minimal_response(client_format, streaming),
                }
            }
            AgentExpectation::ToolResults | AgentExpectation::UserInput => {
                // These are handled by the test harness, not the mock LLM API server
                // Return a minimal response to keep the connection alive
                self.generate_minimal_response(client_format, streaming)
            }
        }
    }

    /// Find the llmResponse that follows a matching userInput event
    fn find_response_for_user_input(
        &mut self,
        scenario: &Scenario,
        request: &ProxyRequest,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        // Extract user input content from the last message
        let user_content = self.extract_last_user_content(request)?;

        // If session was loaded, determine where the session boundary is
        let start_index = if self.session_loaded {
            // Find the sessionStart boundary index
            scenario
                .timeline
                .iter()
                .position(|tagged| matches!(&tagged.event, TimelineEvent::SessionStart { .. }))
                .map(|idx| idx + 1) // Start after the sessionStart event
                .unwrap_or(0)
        } else {
            0
        }
        .max(self.current_event_index.min(scenario.timeline.len()));

        // Match only the first pending visible userInputs block. A userInputs
        // event represents the next expected human input, with alternatives
        // expressed as multiple entries inside that same block. Scanning past a
        // non-matching pending block would allow out-of-order prompts to consume
        // future scenario responses and skip required earlier input.
        for (idx, tagged) in scenario.timeline.iter().enumerate().skip(start_index) {
            if !self.event_visible(tagged) {
                continue;
            }
            if let TimelineEvent::UserInputs { user_inputs } = &tagged.event {
                if self.user_input_entries_match(user_inputs, &user_content) {
                    return self.next_model_response_after_index(
                        scenario,
                        idx,
                        Some(request),
                        client_format,
                        streaming,
                    );
                }
                if tagged.role.is_none()
                    && self.role.as_deref().is_some_and(|role| role != "main_agent")
                {
                    continue;
                }
                return Err(Error::Scenario {
                    message: format!(
                        "Pending userInput did not match request content: {}",
                        user_content
                    ),
                });
            }
        }

        Err(Error::Scenario {
            message: format!("No pending userInput found for content: {}", user_content),
        })
    }

    fn has_visible_user_inputs_at_or_after_cursor(&self, scenario: &Scenario) -> bool {
        let start = self.current_event_index.min(scenario.timeline.len());
        scenario.timeline.iter().skip(start).any(|tagged| {
            self.event_visible(tagged)
                && matches!(&tagged.event, TimelineEvent::UserInputs { .. })
                && (tagged.role.is_some()
                    || self.role.as_deref().is_none_or(|role| role == "main_agent"))
        })
    }

    fn next_model_response_after_index(
        &mut self,
        scenario: &Scenario,
        idx: usize,
        request: Option<&ProxyRequest>,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        let start_idx = (idx + 1).max(self.current_event_index.min(scenario.timeline.len()));
        for next_idx in start_idx..scenario.timeline.len() {
            let tagged = &scenario.timeline[next_idx];
            if !self.event_visible(tagged) {
                continue;
            }
            match &tagged.event {
                TimelineEvent::LlmResponse { llm_response, meta } => {
                    if is_conditional_tool_round_boundary(meta.as_ref())
                        && !tool_round_boundary_applies_to(meta.as_ref(), self.agent_type)
                    {
                        continue;
                    }
                    let mut response_parts = Vec::new();
                    for element in llm_response {
                        match element {
                            ResponseElement::Error { error } => {
                                // Advance the cursor past this error-bearing
                                // event so a subsequent request (e.g., the
                                // production proxy's retry after honoring
                                // Retry-After) sees the next timeline entry.
                                self.current_event_index = next_idx + 1;
                                return self.generate_scripted_error(
                                    error.clone(),
                                    response_parts,
                                    request,
                                    client_format,
                                    streaming,
                                );
                            }
                            _ => {
                                let part = self.response_element_to_response_part(element)?;
                                response_parts.push(part);
                            }
                        }
                    }

                    let look_ahead_idx = self.collect_following_agent_actions(
                        scenario,
                        next_idx + 1,
                        &mut response_parts,
                    );

                    // For protocols that interpret a text-only assistant turn
                    // as end-of-conversation (notably OpenAI Responses, which
                    // is what `codex exec` uses in non-interactive mode), keep
                    // scanning forward if the response we'd emit has no tool
                    // calls but the timeline still has more scripted tool
                    // calls for this role. This bundles the intervening
                    // `llmResponse` text together with the next `agentToolUse`
                    // so the agent keeps executing the scenario instead of
                    // terminating early.
                    let look_ahead_idx = self.maybe_bundle_to_next_tool_use(
                        scenario,
                        look_ahead_idx,
                        &mut response_parts,
                        client_format,
                    );

                    // Advance the session cursor past all consumed events so
                    // subsequent requests don't replay the same content.
                    // Only advance forward — backward matches (replays of earlier
                    // events) should not rewind the cursor.
                    if look_ahead_idx > self.current_event_index {
                        self.current_event_index = look_ahead_idx;
                    }

                    let aggregated = self.process_response_parts(response_parts, request)?;
                    self.pending_hold_ms = aggregated.hold_ms;
                    return if streaming {
                        self.generate_streaming_response(aggregated, client_format)
                    } else {
                        self.generate_api_response(aggregated, client_format)
                    };
                }
                TimelineEvent::AgentToolUse { .. } | TimelineEvent::AgentEdits { .. } => {
                    let mut response_parts = Vec::new();
                    let look_ahead_idx = self.collect_following_agent_actions(
                        scenario,
                        next_idx,
                        &mut response_parts,
                    );
                    if look_ahead_idx > self.current_event_index {
                        self.current_event_index = look_ahead_idx;
                    }
                    let aggregated = self.process_response_parts(response_parts, request)?;
                    self.pending_hold_ms = aggregated.hold_ms;
                    return if streaming {
                        self.generate_streaming_response(aggregated, client_format)
                    } else {
                        self.generate_api_response(aggregated, client_format)
                    };
                }
                TimelineEvent::AgentQuestion { agent_question, .. } => {
                    if self.question_tool_use_for(scenario, agent_question).is_none() {
                        continue;
                    }
                    let mut response_parts = Vec::new();
                    let look_ahead_idx = self.collect_following_agent_actions(
                        scenario,
                        next_idx,
                        &mut response_parts,
                    );
                    if look_ahead_idx > self.current_event_index {
                        self.current_event_index = look_ahead_idx;
                    }
                    if response_parts.is_empty() {
                        continue;
                    }
                    let aggregated = self.process_response_parts(response_parts, request)?;
                    self.pending_hold_ms = aggregated.hold_ms;
                    return if streaming {
                        self.generate_streaming_response(aggregated, client_format)
                    } else {
                        self.generate_api_response(aggregated, client_format)
                    };
                }
                _ => {}
            }
        }
        Err(Error::Scenario {
            message: "Found matching event but no following model response".to_string(),
        })
    }

    /// When the response built so far contains only text/thinking parts (no
    /// tool calls), continue scanning forward to bundle additional
    /// `llmResponse` content and the next visible `agentToolUse` /
    /// `agentEdits` event into the same response.
    ///
    /// This is required for OpenAI Responses clients in non-interactive mode
    /// (e.g. `codex exec`): such clients exit immediately when an assistant
    /// turn arrives without any `function_call` items, so a scenario that
    /// scripts `llmResponse` (text) entries between consecutive `agentToolUse`
    /// entries would otherwise terminate mid-playback. The Anthropic and
    /// Chat Completions formats do not require this bundling (their agents
    /// continue after text-only assistant turns), but applying it uniformly
    /// to all formats is safe: it only fires when no tool call has been
    /// collected yet AND another visible tool use still exists ahead of the
    /// cursor, and the merged response is always a strict superset of the
    /// content the agent would have received anyway across two turns.
    fn maybe_bundle_to_next_tool_use(
        &self,
        scenario: &Scenario,
        mut idx: usize,
        response_parts: &mut Vec<ResponsePart>,
        _client_format: crate::converters::ApiFormat,
    ) -> usize {
        // A held response (`hold`) is a turn of its own by definition: the
        // agent is meant to wait on it, so the tool call that follows is the
        // NEXT turn's, never bundled into this one.
        if response_parts.iter().any(|p| matches!(p, ResponsePart::Hold(_))) {
            return idx;
        }
        // Only bundle when no tool call has been collected yet.
        let has_tool_call = response_parts
            .iter()
            .any(|p| matches!(p, ResponsePart::ToolUse(_) | ResponsePart::FileEdit(_)));
        if has_tool_call {
            return idx;
        }

        // Pre-scan: confirm a future visible AgentToolUse / AgentEdits exists
        // for the active role before consuming any extra LlmResponse content.
        // If the timeline genuinely ends with text content for this role, we
        // must leave it as a terminal text-only response so the agent stops.
        let mut has_future_tool = false;
        for tagged in scenario.timeline.iter().skip(idx) {
            if !self.event_visible(tagged) {
                continue;
            }
            match &tagged.event {
                // AgentQuestion is scripted as a genuine question TOOL call
                // (Agent-Question-Automation M10), so it counts as a future tool
                // use for bundling purposes.
                TimelineEvent::AgentToolUse { .. }
                | TimelineEvent::AgentEdits { .. }
                | TimelineEvent::AgentQuestion { .. } => {
                    has_future_tool = true;
                    break;
                }
                TimelineEvent::AgentPermissionRequest { .. } => {}
                TimelineEvent::LlmResponse { llm_response, meta }
                    if llm_response.is_empty()
                        && is_conditional_tool_round_boundary(meta.as_ref())
                        && tool_round_boundary_applies_to(meta.as_ref(), self.agent_type) =>
                {
                    break;
                }
                TimelineEvent::UserInputs { .. } | TimelineEvent::SessionStart { .. } => {
                    // Hit a synchronization boundary before any tool use —
                    // do not bundle past it.
                    break;
                }
                _ => {}
            }
        }
        if !has_future_tool {
            return idx;
        }

        // Walk forward, merging LlmResponse text and stopping after the first
        // AgentToolUse / AgentEdits. We delegate to
        // `collect_following_agent_actions` once we land on a tool action so
        // subsequent adjacent tool actions are bundled identically to the
        // normal path.
        while idx < scenario.timeline.len() {
            let tagged = &scenario.timeline[idx];
            if !self.event_visible(tagged) {
                idx += 1;
                continue;
            }
            match &tagged.event {
                TimelineEvent::LlmResponse { llm_response, meta } => {
                    if llm_response.is_empty() && is_conditional_tool_round_boundary(meta.as_ref())
                    {
                        if tool_round_boundary_applies_to(meta.as_ref(), self.agent_type) {
                            return idx;
                        }
                        idx += 1;
                        continue;
                    }
                    for element in llm_response {
                        if matches!(element, ResponseElement::Error { .. }) {
                            // Do not bundle past error elements; preserve the
                            // existing error-handling semantics for the caller
                            // by stopping here.
                            return idx;
                        }
                        if let Ok(part) = self.response_element_to_response_part(element) {
                            response_parts.push(part);
                        }
                    }
                    idx += 1;
                }
                TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    response_parts.push(ResponsePart::ToolUse(agent_tool_use.clone()));
                    idx += 1;
                    return self.collect_following_agent_actions(scenario, idx, response_parts);
                }
                TimelineEvent::AgentEdits { agent_edits, .. } => {
                    if Self::response_parts_end_with_edit_tool_use(response_parts) {
                        idx += 1;
                        continue;
                    }
                    response_parts.push(ResponsePart::FileEdit(agent_edits.clone()));
                    idx += 1;
                    return self.collect_following_agent_actions(scenario, idx, response_parts);
                }
                TimelineEvent::AgentQuestion { agent_question, .. } => {
                    if let Some(tool_use) = self.question_tool_use_for(scenario, agent_question) {
                        response_parts.push(ResponsePart::ToolUse(tool_use));
                        // A rendered question BLOCKS the agent until it is
                        // answered, so the post-answer model turn (the follow-up
                        // llmResponse + any post-answer tool use) must be served on
                        // the SUBSEQUENT request that carries the answer — matched
                        // by the question id in `find_response_for_tool_result` —
                        // NOT bundled into this question response. Stop bundling.
                        return idx + 1;
                    }
                    idx += 1;
                }
                TimelineEvent::AgentPermissionRequest { .. } => {
                    idx += 1;
                }
                TimelineEvent::UserInputs { .. } | TimelineEvent::SessionStart { .. } => break,
                _ => {
                    // Unknown / unrelated event — stop bundling here.
                    break;
                }
            }
        }
        idx
    }

    /// qwen-only: after a scripted `agentQuestion` tool use, skip any intervening
    /// narration `llmResponse` events and bundle the immediately-following
    /// `agentToolUse` / `agentEdits` into the SAME model response, so qwen runs
    /// the post-answer command in the same turn it answers the question.
    ///
    /// qwen-code answers `ask_user_question` CLIENT-SIDE via its ACP `onConfirm`
    /// and continues the SAME turn, executing further tool calls that arrived in
    /// the SAME model response; but a post-answer tool call served on a SEPARATE
    /// model response (after the answer round-trips as a tool result) is SILENTLY
    /// DROPPED — verified first-hand against qwen-code 0.14.5 (a question served
    /// alone stalls; the SAME question bundled with the following
    /// `run_shell_command` runs the command and lands the marker).
    ///
    /// Stops at the first bundled tool use (delegating trailing adjacent tool
    /// actions to [`Self::collect_following_agent_actions`]) or at a boundary
    /// (`userInputs` / `sessionStart` / another question / anything else with none
    /// bundled). Narration text between the question and the tool use is
    /// intentionally DROPPED, not bundled: qwen drops a tool call that follows
    /// text in the same turn, so a tool-call-only turn is what it executes.
    fn bundle_qwen_post_question_tool_use(
        &self,
        scenario: &Scenario,
        mut idx: usize,
        response_parts: &mut Vec<ResponsePart>,
    ) -> usize {
        while idx < scenario.timeline.len() {
            let tagged = &scenario.timeline[idx];
            if !self.event_visible(tagged) {
                idx += 1;
                continue;
            }
            match &tagged.event {
                TimelineEvent::LlmResponse { llm_response, meta }
                    if llm_response.is_empty()
                        && is_conditional_tool_round_boundary(meta.as_ref())
                        && tool_round_boundary_applies_to(meta.as_ref(), self.agent_type) =>
                {
                    break;
                }
                TimelineEvent::LlmResponse { .. } => idx += 1,
                TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    response_parts.push(ResponsePart::ToolUse(agent_tool_use.clone()));
                    idx += 1;
                    return self.collect_following_agent_actions(scenario, idx, response_parts);
                }
                TimelineEvent::AgentEdits { agent_edits, .. } => {
                    response_parts.push(ResponsePart::FileEdit(agent_edits.clone()));
                    idx += 1;
                    return self.collect_following_agent_actions(scenario, idx, response_parts);
                }
                _ => break,
            }
        }
        idx
    }

    /// Find the llmResponse that follows a matching tool execution event
    fn find_response_for_tool_result(
        &mut self,
        scenario: &Scenario,
        request: &ProxyRequest,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        self.remember_spawn_agent_outputs(request);

        // Extract tool result content from the last message
        let tool_content = self.extract_last_tool_content(request)?;
        let tool_call_id = self.extract_last_tool_call_id(request)?;

        // Scan timeline to find matching agentToolUse and its following llmResponse
        for (idx, tagged) in scenario.timeline.iter().enumerate() {
            if !self.event_visible(tagged) {
                continue;
            }
            // A native-TUI question (Agent-Question-Automation M12) is answered by
            // the agent sending the question tool's result back (call id = the
            // question id, e.g. Codex `request_user_input`'s `auth_method`). Match
            // it here so the post-answer model turn — held back by the
            // now-unbundled `AgentQuestion` handler — is served on this request.
            if let TimelineEvent::AgentQuestion { agent_question, .. } = &tagged.event {
                if let Some(actual_call_id) = tool_call_id.as_deref() {
                    let answers_this_question = agent_question
                        .questions
                        .iter()
                        .any(|q| q.id.as_deref() == Some(actual_call_id));
                    if answers_this_question {
                        return self.next_model_response_after_index(
                            scenario,
                            idx,
                            Some(request),
                            client_format,
                            streaming,
                        );
                    }
                }
                continue;
            }
            if let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &tagged.event {
                if let Some(actual_call_id) = tool_call_id.as_deref() {
                    if let Some(expected_call_id) = agent_tool_use.tool_call_id.as_deref() {
                        if expected_call_id == actual_call_id {
                            return self.next_model_response_after_index(
                                scenario,
                                idx,
                                Some(request),
                                client_format,
                                streaming,
                            );
                        }
                        continue;
                    }
                }

                let agent_yaml = serde_yaml::to_value(agent_tool_use)?;
                if self.tool_execution_matches(&agent_yaml, &tool_content)? {
                    return self.next_model_response_after_index(
                        scenario,
                        idx,
                        Some(request),
                        client_format,
                        streaming,
                    );
                }
            }
        }

        Err(Error::Scenario {
            message: format!(
                "No matching tool execution found for content: {:?}",
                tool_content
            ),
        })
    }

    fn last_consumed_visible_agent_action_was_edit(&self, scenario: &Scenario) -> bool {
        let upper_bound = self.current_event_index.min(scenario.timeline.len());
        scenario.timeline[..upper_bound]
            .iter()
            .rev()
            .find_map(|tagged| {
                if !self.event_visible(tagged) {
                    return None;
                }
                match &tagged.event {
                    TimelineEvent::AgentEdits { .. } => Some(true),
                    TimelineEvent::AgentToolUse { .. } => Some(false),
                    _ => None,
                }
            })
            .unwrap_or(false)
    }

    fn collect_following_agent_actions(
        &self,
        scenario: &Scenario,
        mut idx: usize,
        response_parts: &mut Vec<ResponsePart>,
    ) -> usize {
        // A held response is a turn of its own (Scenario-Format.md, `hold`):
        // the actions after it are the next turn's.
        if response_parts.iter().any(|part| matches!(part, ResponsePart::Hold(_))) {
            return idx;
        }
        while idx < scenario.timeline.len() {
            let tagged = &scenario.timeline[idx];
            if !self.event_visible(tagged) {
                idx += 1;
                continue;
            }
            match &tagged.event {
                TimelineEvent::LlmResponse { llm_response, meta }
                    if llm_response.is_empty()
                        && is_conditional_tool_round_boundary(meta.as_ref())
                        && !tool_round_boundary_applies_to(meta.as_ref(), self.agent_type) =>
                {
                    idx += 1;
                }
                TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    response_parts.push(ResponsePart::ToolUse(agent_tool_use.clone()));
                    idx += 1;
                }
                TimelineEvent::AgentEdits { agent_edits, .. } => {
                    if Self::response_parts_end_with_edit_tool_use(response_parts) {
                        idx += 1;
                        continue;
                    }
                    response_parts.push(ResponsePart::FileEdit(agent_edits.clone()));
                    idx += 1;
                }
                // Agent-Question-Automation M10: a scenario `agentQuestion` is
                // scripted as the agent's genuine question-tool call (Codex
                // `request_user_input`, …) so a real agent asks the genuine
                // question on cue. Skip it silently for agents with no genuine
                // question tool (no substitution).
                TimelineEvent::AgentQuestion { agent_question, .. } => {
                    if let Some(tool_use) = self.question_tool_use_for(scenario, agent_question) {
                        response_parts.push(ResponsePart::ToolUse(tool_use));
                        idx += 1;
                        // qwen drops a post-answer tool call served on a separate
                        // turn; bundle the following tool use into this question
                        // response so it runs in the same turn (see the helper).
                        if self.agent_type == tool_profiles::AgentSoftware::Qwen {
                            return self.bundle_qwen_post_question_tool_use(
                                scenario,
                                idx,
                                response_parts,
                            );
                        }
                        continue;
                    }
                    idx += 1;
                }
                TimelineEvent::AgentPermissionRequest { .. } => {
                    idx += 1;
                }
                _ => break,
            }
        }
        idx
    }

    fn response_parts_end_with_edit_tool_use(response_parts: &[ResponsePart]) -> bool {
        response_parts
            .iter()
            .rev()
            .find_map(|part| match part {
                ResponsePart::ToolUse(tool_use) => Some(matches!(
                    tool_use.tool_name.as_str(),
                    "editFile" | "edit_file" | "Edit" | "edit" | "search_replace"
                )),
                ResponsePart::FileEdit(_) | ResponsePart::ToolResult(_) => Some(false),
                ResponsePart::Assistant(_)
                | ResponsePart::Think(_)
                | ResponsePart::Usage(_)
                | ResponsePart::Hold(_) => None,
            })
            .unwrap_or(false)
    }

    /// Extract the tool call ID associated with the last tool result, when the
    /// client protocol provides one.
    fn extract_last_tool_call_id(&self, request: &ProxyRequest) -> Result<Option<String>> {
        let messages = request
            .payload
            .get("messages")
            .and_then(|m| m.as_array())
            .or_else(|| request.payload.get("input").and_then(|m| m.as_array()))
            .ok_or_else(|| Error::Scenario {
                message: "No messages found in request payload".to_string(),
            })?;

        let last_message = last_non_system_message(messages).ok_or_else(|| Error::Scenario {
            message: "No non-system messages found".to_string(),
        })?;

        if request.client_format == crate::converters::ApiFormat::OpenAIResponses {
            let tool_item = messages
                .iter()
                .rev()
                .find(|item| {
                    let t = item.get("type").and_then(|t| t.as_str());
                    t == Some("function_call_output")
                        || t == Some("custom_tool_call_output")
                        || t == Some("local_shell_call_output")
                })
                .ok_or_else(|| Error::Scenario {
                    message: "No function_call_output/custom_tool_call_output/local_shell_call_output found in input"
                        .to_string(),
                })?;

            return Ok(tool_item
                .get("call_id")
                .or_else(|| tool_item.get("id"))
                .and_then(|value| value.as_str())
                .map(str::to_string));
        }

        let role =
            last_message
                .get("role")
                .and_then(|r| r.as_str())
                .ok_or_else(|| Error::Scenario {
                    message: "Message missing role field".to_string(),
                })?;

        if role == "user" {
            if let Some(tool_result) = last_anthropic_tool_result_block(last_message) {
                return Ok(tool_result
                    .get("tool_use_id")
                    .and_then(|value| value.as_str())
                    .map(str::to_string));
            }
        }

        if role != "tool" {
            return Err(Error::Scenario {
                message: format!("Expected tool message, got: {}", role),
            });
        }

        Ok(last_message
            .get("tool_call_id")
            .and_then(|value| value.as_str())
            .map(str::to_string))
    }

    /// Extract content from the last user message
    ///
    /// This function handles both:
    /// - OpenAI Chat Completions API format: `{"messages": [...]}`
    /// - OpenAI Responses API format: `{"input": [...]}`
    fn extract_last_user_content(&self, request: &ProxyRequest) -> Result<String> {
        // Try "messages" first (Chat Completions API), then "input" (Responses API)
        let messages = request
            .payload
            .get("messages")
            .and_then(|m| m.as_array())
            .or_else(|| request.payload.get("input").and_then(|m| m.as_array()))
            .ok_or_else(|| Error::Scenario {
                message: "No messages found in request payload".to_string(),
            })?;

        let last_message = last_non_system_message(messages).ok_or_else(|| Error::Scenario {
            message: "No non-system messages found".to_string(),
        })?;

        // Responses API items have "type" field for item type (message, function_call_output, etc.)
        // We need to find the last user message, which might not be the last item
        let user_message = if request.client_format == crate::converters::ApiFormat::OpenAIResponses
        {
            // For Responses API, find the last role-bearing user message or a
            // Codex collaboration `agent_message`. A `fork_turns: none` child
            // receives its delegated prompt only in the latter shape.
            messages
                .iter()
                .rev()
                .find(|item| {
                    openai_responses_message_role(item) == Some("user")
                        || item.get("type").and_then(JsonValue::as_str) == Some("agent_message")
                })
                .ok_or_else(|| Error::Scenario {
                    message: "No user or agent message found in input".to_string(),
                })?
        } else {
            // For Chat Completions, the last message should be a user message
            let role = last_message.get("role").and_then(|r| r.as_str()).ok_or_else(|| {
                Error::Scenario {
                    message: "Message missing role field".to_string(),
                }
            })?;

            if role != "user" {
                return Err(Error::Scenario {
                    message: format!("Expected user message, got: {}", role),
                });
            }
            last_message
        };

        let content = user_message.get("content").ok_or_else(|| Error::Scenario {
            message: "User message missing content field".to_string(),
        })?;

        extract_text_from_content(content).ok_or_else(|| Error::Scenario {
            message: "Unsupported content format in user message".to_string(),
        })
    }

    /// Extract tool result content from the last tool message
    ///
    /// This function handles both:
    /// - OpenAI Chat Completions API format: `{"messages": [{"role": "tool", "content": ...}]}`
    /// - OpenAI Responses API format: `{"input": [{"type": "function_call_output", "output": ...}]}`
    fn extract_last_tool_content(&self, request: &ProxyRequest) -> Result<serde_json::Value> {
        // Try "messages" first (Chat Completions API), then "input" (Responses API)
        let messages = request
            .payload
            .get("messages")
            .and_then(|m| m.as_array())
            .or_else(|| request.payload.get("input").and_then(|m| m.as_array()))
            .ok_or_else(|| Error::Scenario {
                message: "No messages found in request payload".to_string(),
            })?;

        let last_message = last_non_system_message(messages).ok_or_else(|| Error::Scenario {
            message: "No non-system messages found".to_string(),
        })?;

        // Handle Responses API format where tool results come as
        // "function_call_output", "custom_tool_call_output" (Codex's freeform
        // tools like apply_patch), or "local_shell_call_output" (Codex's
        // built-in exec_command shell tool).
        if request.client_format == crate::converters::ApiFormat::OpenAIResponses {
            // For Responses API, find the last *_output item
            let tool_item = messages
                .iter()
                .rev()
                .find(|item| {
                    let t = item.get("type").and_then(|t| t.as_str());
                    t == Some("function_call_output")
                        || t == Some("custom_tool_call_output")
                        || t == Some("local_shell_call_output")
                })
                .ok_or_else(|| Error::Scenario {
                    message: "No function_call_output/custom_tool_call_output/local_shell_call_output found in input"
                        .to_string(),
                })?;

            // Extract the output field
            let output = tool_item.get("output").ok_or_else(|| Error::Scenario {
                message: "function_call_output missing output field".to_string(),
            })?;

            return Ok(output.clone());
        }

        // Standard Chat Completions format
        let role =
            last_message
                .get("role")
                .and_then(|r| r.as_str())
                .ok_or_else(|| Error::Scenario {
                    message: "Message missing role field".to_string(),
                })?;

        if role == "user" {
            if let Some(tool_result) = last_anthropic_tool_result_block(last_message) {
                return Ok(tool_result
                    .get("content")
                    .cloned()
                    .unwrap_or_else(|| tool_result.clone()));
            }
        }

        if role != "tool" {
            return Err(Error::Scenario {
                message: format!("Expected tool message, got: {}", role),
            });
        }

        let content = last_message.get("content").ok_or_else(|| Error::Scenario {
            message: "Tool message missing content field".to_string(),
        })?;

        Ok(content.clone())
    }

    fn last_tool_result_indicates_incomplete_execution(
        &self,
        request: &ProxyRequest,
    ) -> Result<bool> {
        let content = self.extract_last_tool_content(request)?;
        Ok(Self::tool_result_indicates_incomplete_execution(&content))
    }

    fn last_tool_result_rejects_successful_agent_tool_use(
        &self,
        scenario: &Scenario,
        request: &ProxyRequest,
    ) -> Result<Option<String>> {
        let content = self.extract_last_tool_content(request)?;
        if !Self::tool_result_indicates_failed_execution(&content) {
            return Ok(None);
        }

        let tool_call_id = self.extract_last_tool_call_id(request)?;
        let matching_tool_use = if let Some(actual_call_id) = tool_call_id.as_deref() {
            scenario.timeline.iter().find_map(|tagged| {
                if !self.event_visible(tagged) {
                    return None;
                }
                match &tagged.event {
                    TimelineEvent::AgentToolUse { agent_tool_use, .. }
                        if agent_tool_use.tool_call_id.as_deref() == Some(actual_call_id) =>
                    {
                        Some(agent_tool_use)
                    }
                    _ => None,
                }
            })
        } else {
            None
        }
        .or_else(|| self.most_recent_visible_agent_tool_use(scenario));

        let Some(agent_tool_use) = matching_tool_use else {
            return Ok(None);
        };
        if !Self::agent_tool_use_expects_success(agent_tool_use) {
            return Ok(None);
        }

        Ok(Some(format!(
            "Tool result for call id {} indicates failure/error, but scenario agentToolUse '{}' expected status ok; refusing to advance scenario playback",
            tool_call_id.as_deref().unwrap_or("<none>"),
            agent_tool_use.tool_name
        )))
    }

    fn most_recent_visible_agent_tool_use<'a>(
        &self,
        scenario: &'a Scenario,
    ) -> Option<&'a ToolUseData> {
        let upper_bound = self.current_event_index.min(scenario.timeline.len());
        scenario.timeline[..upper_bound].iter().rev().find_map(|tagged| {
            if !self.event_visible(tagged) {
                return None;
            }
            match &tagged.event {
                TimelineEvent::AgentToolUse { agent_tool_use, .. } => Some(agent_tool_use),
                _ => None,
            }
        })
    }

    fn agent_tool_use_expects_success(agent_tool_use: &ToolUseData) -> bool {
        let status = agent_tool_use.status.as_deref().unwrap_or("ok");
        matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "ok" | "success" | "succeeded" | "completed"
        )
    }

    fn tool_result_indicates_incomplete_execution(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(text) => Self::text_indicates_incomplete_execution(text),
            serde_json::Value::Array(values) => {
                values.iter().any(Self::tool_result_indicates_incomplete_execution)
            }
            serde_json::Value::Object(object) => {
                object.values().any(Self::tool_result_indicates_incomplete_execution)
            }
            _ => false,
        }
    }

    fn text_indicates_incomplete_execution(text: &str) -> bool {
        text.contains("<command with shellId:")
            && text.contains(" is still running after ")
            && text.contains("The command is still running")
    }

    fn tool_result_indicates_failed_execution(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(text) => Self::text_indicates_failed_execution(text),
            serde_json::Value::Array(values) => {
                values.iter().any(Self::tool_result_indicates_failed_execution)
            }
            serde_json::Value::Object(object) => object.iter().any(|(key, value)| {
                let key = key.to_ascii_lowercase();
                match key.as_str() {
                    "success" => value.as_bool() == Some(false),
                    "is_error" | "failed" => value.as_bool() == Some(true),
                    "status" => {
                        value.as_str().is_some_and(Self::status_text_indicates_failed_execution)
                    }
                    "exit_code" | "exitcode" => value.as_i64().is_some_and(|code| code != 0),
                    "error" => Self::error_value_indicates_failed_execution(value),
                    _ => Self::tool_result_indicates_failed_execution(value),
                }
            }),
            _ => false,
        }
    }

    fn error_value_indicates_failed_execution(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Null => false,
            serde_json::Value::Bool(value) => *value,
            serde_json::Value::String(text) => {
                let text = text.trim();
                !text.is_empty()
                    && !matches!(
                        text.to_ascii_lowercase().as_str(),
                        "false" | "none" | "null"
                    )
            }
            serde_json::Value::Array(values) => {
                values.iter().any(Self::error_value_indicates_failed_execution)
            }
            serde_json::Value::Object(object) => !object.is_empty(),
            _ => false,
        }
    }

    fn status_text_indicates_failed_execution(text: &str) -> bool {
        matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "error" | "failed" | "failure" | "errored"
        )
    }

    fn text_indicates_failed_execution(text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }

        let lower = text.to_ascii_lowercase();

        // Respect explicit success markers in shell-style output. Codex's
        // exec_command wrapper always prefixes results with structured metadata
        // including a "Process exited with code N" line, so when that line says
        // 0 we should treat the underlying command as successful regardless of
        // any incidental "failed to" / "no such file" substrings in tool output
        // (e.g. cargo's benign "warning: failed to save last-use data").
        if Self::text_indicates_explicit_success(&lower) {
            return false;
        }

        lower.starts_with("error:")
            || lower.starts_with("error ")
            || lower.starts_with("failed:")
            || lower.starts_with("failure:")
            || lower.starts_with("exception:")
            || lower.starts_with("traceback")
            || lower.contains("permission denied")
            || lower.contains("no such file or directory")
            || lower.contains("tool execution failed")
            || lower.contains("command failed")
            || lower.contains("failed to ")
            || (lower.contains("is not absolute")
                && lower.contains("please provide an absolute path"))
    }

    /// Returns true if the lowercased output explicitly signals the underlying
    /// command exited successfully. This recognises codex's
    /// `Process exited with code 0` metadata line (and a few common variants)
    /// emitted by other shell tools.
    fn text_indicates_explicit_success(lower: &str) -> bool {
        for line in lower.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("process exited with code 0")
                || trimmed.starts_with("exit code: 0")
                || trimmed.starts_with("exit code 0")
                || trimmed.starts_with("exit status: 0")
                || trimmed.starts_with("exit status 0")
            {
                return true;
            }
        }
        false
    }

    /// Check new typed user input entries
    fn user_input_entries_match(&self, entries: &[UserInputEntry], actual_content: &str) -> bool {
        entries.iter().any(|entry| {
            extract_prompt_from_input_content(&entry.input)
                .map(|prompt| user_input_text_matches(actual_content, &prompt))
                .unwrap_or(false)
        })
    }

    /// Check if a scenario agentToolUse event matches the actual tool result content
    fn tool_execution_matches(
        &self,
        scenario_tool_use: &serde_yaml::Value,
        actual_tool_content: &serde_json::Value,
    ) -> Result<bool> {
        // For now, do a simple check - look for the expected result in the scenario
        // This could be enhanced to match tool_call_id, tool_name, etc.

        // Extract expected result from scenario tool use
        if let Some(result) = scenario_tool_use.get("result") {
            match (result, actual_tool_content) {
                (serde_yaml::Value::String(expected), serde_json::Value::String(actual)) => {
                    // Tool outputs often wrap the expected result in a short
                    // status sentence; require the expected text to be present
                    // instead of requiring byte-for-byte equality.
                    Ok(if expected.is_empty() {
                        actual.is_empty()
                    } else {
                        actual.contains(expected)
                            || Self::write_file_created_result_matches(
                                scenario_tool_use,
                                expected,
                                actual,
                            )
                    })
                }
                (serde_yaml::Value::String(expected), serde_json::Value::Array(content_blocks)) => {
                    // Check if any content block contains the expected result
                    for block in content_blocks {
                        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                            if text.contains(expected) {
                                return Ok(true);
                            }
                        }
                    }
                    Ok(false)
                }
                _ => {
                    // For other formats, just return true for now (could be enhanced)
                    Ok(true)
                }
            }
        } else {
            // If no expected result in scenario, accept any tool result
            Ok(true)
        }
    }

    fn write_file_created_result_matches(
        scenario_tool_use: &serde_yaml::Value,
        expected: &str,
        actual: &str,
    ) -> bool {
        let expected = expected.trim().trim_end_matches('.').to_ascii_lowercase();
        if !matches!(
            expected.as_str(),
            "file created" | "file created successfully"
        ) {
            return false;
        }

        let tool_name = scenario_tool_use
            .get("toolName")
            .or_else(|| scenario_tool_use.get("tool_name"))
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if !matches!(tool_name, "writeFile" | "write") {
            return false;
        }

        let actual_lower = actual.trim().to_ascii_lowercase();
        if !actual_lower.starts_with("the file ") || !actual_lower.contains(" has been created") {
            return false;
        }

        Self::scenario_tool_path(scenario_tool_use).is_some_and(|path| {
            let path = path.trim();
            !path.is_empty()
                && (actual.contains(path)
                    || std::path::Path::new(path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| !name.is_empty() && actual.contains(name)))
        })
    }

    fn scenario_tool_path(scenario_tool_use: &serde_yaml::Value) -> Option<&str> {
        let args = scenario_tool_use.get("args")?;
        ["path", "filePath", "target_file", "targetFile"]
            .iter()
            .find_map(|key| args.get(*key)?.as_str())
    }

    /// Find the next response in the scenario sequentially (fallback for backward compatibility)
    fn find_next_sequential_response(
        &mut self,
        scenario: &Scenario,
        request: Option<&ProxyRequest>,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        'timeline: while self.current_event_index < scenario.timeline.len() {
            let tagged = &scenario.timeline[self.current_event_index];
            if !self.event_visible(tagged) {
                self.current_event_index += 1;
                continue;
            }
            match &tagged.event {
                TimelineEvent::LlmResponse { llm_response, meta } => {
                    if is_conditional_tool_round_boundary(meta.as_ref())
                        && !tool_round_boundary_applies_to(meta.as_ref(), self.agent_type)
                    {
                        self.current_event_index += 1;
                        continue;
                    }
                    let mut response_parts = Vec::new();
                    for element in llm_response {
                        match element {
                            ResponseElement::Error { error } => {
                                match self.error_step_answer(error) {
                                    ErrorStepAnswer::Repeat => {}
                                    ErrorStepAnswer::Once => {
                                        // Advance past this llmResponse so a
                                        // subsequent request (e.g., the
                                        // production proxy's retry after
                                        // honoring Retry-After) gets the next
                                        // timeline entry instead of replaying
                                        // this error indefinitely.
                                        self.current_event_index += 1;
                                    }
                                    ErrorStepAnswer::WindowPassed => {
                                        // The provider is scripted to answer
                                        // again: this request is the next
                                        // step's.
                                        self.current_event_index += 1;
                                        continue 'timeline;
                                    }
                                }
                                return self.generate_scripted_error(
                                    error.clone(),
                                    response_parts,
                                    request,
                                    client_format,
                                    streaming,
                                );
                            }
                            _ => {
                                let part = self.response_element_to_response_part(element)?;
                                response_parts.push(part);
                            }
                        }
                    }
                    let look_ahead_idx = self.collect_following_agent_actions(
                        scenario,
                        self.current_event_index + 1,
                        &mut response_parts,
                    );
                    self.current_event_index = self.maybe_bundle_to_next_tool_use(
                        scenario,
                        look_ahead_idx,
                        &mut response_parts,
                        client_format,
                    );

                    let aggregated = self.process_response_parts(response_parts, request)?;
                    self.pending_hold_ms = aggregated.hold_ms;
                    return if streaming {
                        self.generate_streaming_response(aggregated, client_format)
                    } else {
                        self.generate_api_response(aggregated, client_format)
                    };
                }
                TimelineEvent::AgentToolUse { .. } | TimelineEvent::AgentEdits { .. } => {
                    let mut response_parts = Vec::new();
                    self.current_event_index = self.collect_following_agent_actions(
                        scenario,
                        self.current_event_index,
                        &mut response_parts,
                    );
                    let aggregated = self.process_response_parts(response_parts, request)?;
                    self.pending_hold_ms = aggregated.hold_ms;
                    return if streaming {
                        self.generate_streaming_response(aggregated, client_format)
                    } else {
                        self.generate_api_response(aggregated, client_format)
                    };
                }
                _ => {
                    self.current_event_index += 1;
                }
            }
        }
        // All timeline events have been consumed.
        tracing::debug!("Scenario exhausted — returning minimal end_turn response");
        self.generate_minimal_response(client_format, streaming)
    }

    /// How the `error` step at the cursor answers the request in hand.
    ///
    /// Without `repeatForMs` it answers once. With it, the step answers every
    /// request until that long after it first matched; the first request
    /// after the window belongs to the next step.
    fn error_step_answer(&mut self, error: &ErrorData) -> ErrorStepAnswer {
        let Some(window) = error.repeat_for_ms.filter(|ms| *ms > 0) else {
            return ErrorStepAnswer::Once;
        };
        let window = std::time::Duration::from_millis(window);
        match self.error_repeat {
            Some((index, first_matched)) if index == self.current_event_index => {
                if first_matched.elapsed() < window {
                    self.repeated_error_answers += 1;
                    ErrorStepAnswer::Repeat
                } else {
                    self.error_repeat = None;
                    ErrorStepAnswer::WindowPassed
                }
            }
            _ => {
                self.error_repeat = Some((self.current_event_index, std::time::Instant::now()));
                ErrorStepAnswer::Repeat
            }
        }
    }

    /// Analyze conversation history to determine what the agent is currently expecting
    ///
    /// This function handles both:
    /// - OpenAI Chat Completions API format: `{"messages": [...]}`
    /// - OpenAI Responses API format: `{"input": [...]}`
    fn analyze_agent_expectation(&self, request: &ProxyRequest) -> Result<AgentExpectation> {
        // Try "messages" first (Chat Completions API), then "input" (Responses API)
        let messages = request
            .payload
            .get("messages")
            .and_then(|m| m.as_array())
            .or_else(|| request.payload.get("input").and_then(|m| m.as_array()))
            .ok_or_else(|| Error::Scenario {
                message: "No messages found in request payload".to_string(),
            })?;

        if messages.is_empty() {
            return Err(Error::Scenario {
                message: "Empty messages array in request".to_string(),
            });
        }

        // A provider may append metadata-only system messages after the real
        // conversational item. Those must not mask a user prompt or tool result.
        let last_message = last_non_system_message(messages).ok_or_else(|| Error::Scenario {
            message: "No non-system messages found in request".to_string(),
        })?;

        // Handle Responses API format where items have "type" field
        if request.client_format == crate::converters::ApiFormat::OpenAIResponses {
            let item_type = last_message.get("type").and_then(|t| t.as_str());
            if let Some(role) = openai_responses_message_role(last_message) {
                return match role {
                    "user" => Ok(AgentExpectation::AssistantResponse),
                    "assistant" => Ok(AgentExpectation::UserInput),
                    _ => Ok(AgentExpectation::AssistantResponse),
                };
            }

            match item_type {
                Some("function_call_output")
                | Some("custom_tool_call_output")
                | Some("local_shell_call_output") => {
                    // Tool result - agent expects next response
                    Ok(AgentExpectation::NextResponse)
                }
                Some("function_call") | Some("custom_tool_call") | Some("local_shell_call") => {
                    // Function call item - agent expects tool results
                    Ok(AgentExpectation::ToolResults)
                }
                _ => {
                    // Default to looking for user message
                    Ok(AgentExpectation::AssistantResponse)
                }
            }
        } else {
            // Standard Chat Completions format
            let role = last_message.get("role").and_then(|r| r.as_str()).ok_or_else(|| {
                Error::Scenario {
                    message: "Message missing role field".to_string(),
                }
            })?;

            match role {
                "assistant" => {
                    // Check if assistant message has tool calls
                    if let Some(tool_calls) = last_message.get("tool_calls") {
                        if tool_calls.is_array() && !tool_calls.as_array().unwrap().is_empty() {
                            return Ok(AgentExpectation::ToolResults);
                        }
                    }
                    // Assistant message without tool calls - agent expects user input
                    Ok(AgentExpectation::UserInput)
                }
                "user" => {
                    if last_anthropic_tool_result_block(last_message).is_some() {
                        return Ok(AgentExpectation::NextResponse);
                    }
                    // User message - agent expects assistant response
                    Ok(AgentExpectation::AssistantResponse)
                }
                "tool" => {
                    // Tool result - agent expects next response (could be assistant or user input)
                    Ok(AgentExpectation::NextResponse)
                }
                "system" => {
                    // System message - shouldn't normally happen at the end, but treat as expecting assistant response
                    Ok(AgentExpectation::AssistantResponse)
                }
                _ => Err(Error::Scenario {
                    message: format!("Unknown message role: {}", role),
                }),
            }
        }
    }

    /// Check if a request contains meaningful content that should trigger scenario playback
    ///
    /// This function handles both:
    /// - OpenAI Chat Completions API format: `{"messages": [...]}`
    /// - OpenAI Responses API format: `{"input": [...]}`
    fn is_meaningful_request(&self, request: &ProxyRequest) -> bool {
        // Try "messages" first (Chat Completions API), then "input" (Responses API)
        let messages = request
            .payload
            .get("messages")
            .and_then(|m| m.as_array())
            .or_else(|| request.payload.get("input").and_then(|m| m.as_array()));

        if let Some(messages_array) = messages {
            for message in messages_array {
                if let Some(content) = message.get("content") {
                    match content {
                        serde_json::Value::String(text) => {
                            // Consider requests with more than 3 characters as meaningful
                            // This filters out very short test requests like "count" but allows
                            // legitimate short requests like "test"
                            if text.len() > 3 {
                                return true;
                            }
                        }
                        serde_json::Value::Array(content_blocks) => {
                            // Handle array content (for complex content blocks)
                            for block in content_blocks {
                                // Check for "text" field (Chat Completions) or input_text type (Responses API)
                                if let Some(text) = block.get("text") {
                                    if let Some(text_str) = text.as_str() {
                                        if text_str.len() > 3 {
                                            return true;
                                        }
                                    }
                                }
                            }
                        }
                        _ => continue,
                    }
                }
            }
        }
        false
    }

    fn classify_non_user_facing_utility_request(
        &self,
        request: &ProxyRequest,
    ) -> Option<UtilityRequestKind> {
        if self.agent_type == tool_profiles::AgentSoftware::Grok
            && request.client_format == crate::converters::ApiFormat::OpenAIResponses
            && Self::is_grok_session_title_request(&request.payload)
        {
            return Some(UtilityRequestKind::SessionTitleTool);
        }

        // Codex 0.154.0 titles the thread with a request issued CONCURRENTLY
        // with the real turn, not before it. The wrapper embeds the user prompt
        // verbatim ("...Do not answer the request.\n\nUser prompt:\n<prompt>"),
        // and `user_input_text_matches` matches with `contains`, so whichever of
        // the two requests reaches the player first consumes the scripted
        // answer. When the title request wins, the real turn reads past the
        // script and Codex reports `task_complete last_agent_message: null`.
        if request.client_format == crate::converters::ApiFormat::OpenAIResponses
            && Self::is_codex_task_title_request(&request.payload)
        {
            return Some(UtilityRequestKind::StructuredTitle);
        }

        // Checked BEFORE the tool-catalogue guard below, because this shape
        // breaks that guard's assumption.
        //
        // The guard exists because a real conversational turn declares the
        // session's tools and a housekeeping turn does not. Claude Code's
        // session-title request declares them anyway — it is issued from inside
        // a live session and inherits its catalogue — so without this it looks
        // like a scenario turn and CONSUMES one. The symptom is remote from the
        // cause: a scenario whose steps are all present answers one request
        // with the next step's response and the following request with
        // "scenario exhausted".
        if Self::is_wrapped_session_title_request(&request.payload) {
            return Some(UtilityRequestKind::Title);
        }

        if Self::request_declares_tools(&request.payload) {
            return None;
        }

        let messages = Self::extract_text_messages_for_classification(&request.payload);
        if messages.is_empty() {
            return None;
        }

        if let Some(kind) = Self::classify_instruction_role_utility(&messages) {
            return Some(kind);
        }

        if self.agent_type == tool_profiles::AgentSoftware::Opencode {
            return Self::classify_opencode_user_template_utility(&messages);
        }

        Self::classify_background_history_utility(&messages)
    }

    fn is_grok_session_title_request(payload: &JsonValue) -> bool {
        let Some(tool_choice) = payload.get("tool_choice").and_then(|value| value.as_object())
        else {
            return false;
        };

        if tool_choice.get("type").and_then(|value| value.as_str()) != Some("function")
            || tool_choice.get("name").and_then(|value| value.as_str()) != Some("session_title")
        {
            return false;
        }

        payload.get("tools").and_then(|value| value.as_array()).is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool.get("type").and_then(|value| value.as_str()) == Some("function")
                    && tool.get("name").and_then(|value| value.as_str()) == Some("session_title")
            })
        })
    }

    /// Codex's own task-title call, recognized from its request shape alone.
    ///
    /// All three signals are required, and each is load-bearing:
    ///
    /// 1. **No tool surface.** A real Codex turn always declares its catalog
    ///    (0.154.0 declares 10 tools); the title call declares none.
    /// 2. **A title-only strict structured output.** `text.format` is a
    ///    `json_schema` whose object has exactly one property, `title`, and
    ///    requires exactly that key. The schema NAME (`codex_output_schema`)
    ///    is deliberately NOT a signal: Codex stamps that name on every
    ///    `--output-schema` call, so keying on it would swallow a scenario's
    ///    own structured-output turn.
    /// 3. **Codex's titling instruction** in the last user `input_text`:
    ///    "single-line task title" plus one of the two wrappers the 0.154.0
    ///    binary carries — "User prompt:" (first title) or "Recent
    ///    conversation messages:" (re-title). This is the analogue of the
    ///    `<session>` wrapper above: proof that the agent is titling ITSELF,
    ///    which is never a step a scenario scripted.
    fn is_codex_task_title_request(payload: &JsonValue) -> bool {
        if Self::request_declares_tools(payload) {
            return false;
        }
        if !Self::is_single_title_json_schema(payload) {
            return false;
        }
        let Some(last_user_text) = Self::extract_text_messages_for_classification(payload)
            .into_iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.text)
        else {
            return false;
        };
        let normalized = Self::normalize_classification_text(&last_user_text);
        normalized.contains("single-line task title")
            && (normalized.contains("user prompt:")
                || normalized.contains("recent conversation messages:"))
    }

    /// `text.format` is a strict JSON schema for an object whose only property
    /// is a required `title`.
    fn is_single_title_json_schema(payload: &JsonValue) -> bool {
        let Some(format) = payload.get("text").and_then(|text| text.get("format")) else {
            return false;
        };
        if format.get("type").and_then(|value| value.as_str()) != Some("json_schema") {
            return false;
        }
        let Some(schema) = format.get("schema") else {
            return false;
        };
        let required_is_title_only = schema
            .get("required")
            .and_then(|value| value.as_array())
            .is_some_and(|required| required.len() == 1 && required[0].as_str() == Some("title"));
        let properties_are_title_only = schema
            .get("properties")
            .and_then(|value| value.as_object())
            .is_some_and(|properties| properties.len() == 1 && properties.contains_key("title"));
        required_is_title_only && properties_are_title_only
    }

    /// A session-title request that carries the session's own conversation
    /// wrapped in `<session>` tags.
    ///
    /// Both halves are required. The instruction alone would also match a
    /// scenario whose prompt happens to ask a model for a title; the `<session>`
    /// wrapper is what identifies the agent summarizing ITSELF, which is never
    /// a step a scenario scripted.
    fn is_wrapped_session_title_request(payload: &JsonValue) -> bool {
        let messages = Self::extract_text_messages_for_classification(payload);
        let asks_for_a_title = messages.iter().any(|message| {
            matches!(
                message.role.as_str(),
                "system" | "developer" | "instruction"
            ) && Self::classify_utility_instruction_text(&message.text)
                == Some(UtilityRequestKind::Title)
        });
        asks_for_a_title
            && messages
                .iter()
                .any(|message| message.role == "user" && message.text.contains("<session>"))
    }

    fn request_declares_tools(payload: &JsonValue) -> bool {
        for key in ["tools", "functions"] {
            match payload.get(key) {
                Some(JsonValue::Array(values)) if !values.is_empty() => return true,
                Some(JsonValue::Object(values)) if !values.is_empty() => return true,
                _ => {}
            }
        }
        false
    }

    fn extract_text_messages_for_classification(payload: &JsonValue) -> Vec<RequestTextMessage> {
        let mut messages = Vec::new();

        if let Some(instructions) = payload.get("instructions").and_then(extract_text_from_content)
        {
            messages.push(RequestTextMessage {
                role: "developer".to_string(),
                text: instructions,
            });
        }

        if let Some(system) = payload
            .get("system")
            .map(Self::extract_all_text_from_content)
            .filter(|text| !text.trim().is_empty())
        {
            messages.push(RequestTextMessage {
                role: "system".to_string(),
                text: system,
            });
        }

        let (raw_messages, responses_input) =
            if let Some(raw_messages) = payload.get("messages").and_then(|m| m.as_array()) {
                (raw_messages, false)
            } else if let Some(raw_messages) = payload.get("input").and_then(|m| m.as_array()) {
                (raw_messages, true)
            } else {
                return messages;
            };

        for message in raw_messages {
            let role = if responses_input {
                openai_responses_message_role(message).unwrap_or_default()
            } else {
                message.get("role").and_then(|role| role.as_str()).unwrap_or_default()
            };
            if role.is_empty() {
                continue;
            }
            let Some(content) = message.get("content") else {
                continue;
            };
            let text = Self::extract_all_text_from_content(content);
            if text.trim().is_empty() {
                continue;
            }
            messages.push(RequestTextMessage {
                role: role.to_string(),
                text,
            });
        }

        messages
    }

    fn extract_all_text_from_content(content: &JsonValue) -> String {
        extract_text_from_content(content).unwrap_or_default()
    }

    fn classify_instruction_role_utility(
        messages: &[RequestTextMessage],
    ) -> Option<UtilityRequestKind> {
        messages
            .iter()
            .filter(|message| {
                matches!(
                    message.role.as_str(),
                    "system" | "developer" | "instruction"
                )
            })
            .find_map(|message| Self::classify_utility_instruction_text(&message.text))
    }

    fn classify_opencode_user_template_utility(
        messages: &[RequestTextMessage],
    ) -> Option<UtilityRequestKind> {
        let user_messages =
            messages.iter().filter(|message| message.role == "user").collect::<Vec<_>>();

        let first_user = user_messages.first()?;
        let first_kind = Self::classify_utility_instruction_text(&first_user.text);

        // OpenCode sends title generation as a wrapper prompt plus the real
        // user prompt. A single user message that asks for a title remains a
        // legitimate scenario prompt.
        if user_messages.len() > 1 && first_kind == Some(UtilityRequestKind::Title) {
            return first_kind;
        }

        let combined_user_text = user_messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let normalized = Self::normalize_classification_text(&combined_user_text);

        if normalized.contains("text to summarize")
            && normalized.contains("<text>")
            && normalized.contains("</text>")
        {
            return Some(UtilityRequestKind::Summary);
        }
        if normalized.contains("provide a detailed prompt for continuing our conversation") {
            return Some(UtilityRequestKind::ContinuationPrompt);
        }

        None
    }

    fn classify_background_history_utility(
        messages: &[RequestTextMessage],
    ) -> Option<UtilityRequestKind> {
        let has_history = messages
            .iter()
            .any(|message| matches!(message.role.as_str(), "assistant" | "tool"));
        if !has_history {
            return None;
        }

        messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .and_then(|message| Self::classify_history_utility_text(&message.text))
    }

    fn classify_history_utility_text(text: &str) -> Option<UtilityRequestKind> {
        let normalized = Self::normalize_classification_text(text);
        if (normalized.contains("summarize")
            || normalized.contains("summary")
            || normalized.contains("condense"))
            && (normalized.contains("conversation")
                || normalized.contains("previous messages")
                || normalized.contains("assistant history"))
        {
            return Some(UtilityRequestKind::Summary);
        }
        if normalized.contains("continuing our conversation")
            || normalized.contains("continue this conversation")
        {
            return Some(UtilityRequestKind::ContinuationPrompt);
        }
        if (normalized.contains("classify") || normalized.contains("classification"))
            && (normalized.contains("respond with")
                || normalized.contains("return only")
                || normalized.contains("one of"))
        {
            return Some(UtilityRequestKind::Classification);
        }
        None
    }

    fn classify_utility_instruction_text(text: &str) -> Option<UtilityRequestKind> {
        let normalized = Self::normalize_classification_text(text);

        // Claude Code 2.1.272 titles the session with an eager FIRST-turn
        // request ("You are naming a coding session so the user can pick it
        // out of a long list of sessions ...", user text `<session>`-wrapped).
        // Without this pattern the titling call is not recognised as utility
        // traffic and consumes the scenario's first scripted turn, so the real
        // prompt that follows meets "scenario exhausted" and the agent reports
        // an empty response.
        if normalized.contains("naming a coding session")
            || normalized.contains("generate a title for this conversation")
            || normalized.contains("create a title for this conversation")
            || normalized.contains("conversation title")
                && (normalized.contains("generate")
                    || normalized.contains("create")
                    || normalized.contains("write"))
            || normalized.contains("generate a short title")
                && normalized.contains("describes the topic of the user")
                && normalized.contains("reply with only the title")
            // goose 1.50.1 titles the session from a request issued ahead of
            // the real turn, on the same chat endpoint and with no tools. Its
            // user message embeds the prompt verbatim between
            // `---BEGIN USER MESSAGES---` markers, so `user_input_text_matches`
            // (which matches with `contains`) hands it the scripted answer; the
            // real turn then gets an empty response, and goose persists "The
            // model returned an empty response. Please resend your message to
            // continue." and retries. Verbatim from the 1.50.1 wire capture.
            || normalized.contains("generate a short title")
                && normalized.contains("for this conversation")
                && normalized.contains("reply with only the title")
            || normalized.contains("generate a concise")
                && normalized.contains("title")
                && normalized.contains("return json")
            // AntiGravity 1.3.5 titles the conversation from a tool-less
            // request issued ahead of the real turn ("You are a conversation
            // title generator. ... Respond with ONLY a short conversation
            // title"). "generator" does not contain "generate", so the rule
            // above misses it; answered from the timeline it consumed the first
            // scripted step, and a scripted tool call went to the title.
            || normalized.contains("conversation title generator")
                && normalized.contains("respond with only a short conversation title")
        {
            return Some(UtilityRequestKind::Title);
        }
        if Self::is_explicit_summary_instruction(&normalized) {
            return Some(UtilityRequestKind::Summary);
        }
        if Self::is_explicit_continuation_instruction(&normalized) {
            return Some(UtilityRequestKind::ContinuationPrompt);
        }
        if (normalized.contains("classify") || normalized.contains("classification"))
            && (normalized.contains("respond with")
                || normalized.contains("return only")
                || normalized.contains("one of"))
        {
            return Some(UtilityRequestKind::Classification);
        }
        None
    }

    fn is_explicit_summary_instruction(normalized: &str) -> bool {
        [
            "the following is the text to summarize",
            "summarize the conversation",
            "summarize this conversation",
            "summarize our conversation",
            "summarize previous messages",
            "summarize the previous messages",
            "summarize assistant history",
            "summarize the assistant history",
            "generate a summary",
            "create a summary",
            "write a summary",
            "provide a summary",
            "produce a summary",
            "condense the conversation",
            "condense this conversation",
            "condense our conversation",
            "your task is to summarize",
            "please summarize",
        ]
        .iter()
        .any(|needle| normalized.contains(needle))
    }

    fn is_explicit_continuation_instruction(normalized: &str) -> bool {
        let asks_for_continuation_prompt = normalized
            .contains("provide a detailed prompt for continuing our conversation")
            || normalized.contains("prompt for continuing our conversation");
        asks_for_continuation_prompt
            && ![
                "do not",
                "don't",
                "unless asked",
                "unless explicitly asked",
                "only when requested",
                "only when explicitly requested",
                "when requested",
                "when explicitly requested",
            ]
            .iter()
            .any(|needle| normalized.contains(needle))
    }

    fn normalize_classification_text(text: &str) -> String {
        text.to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn generate_utility_response(
        &self,
        kind: UtilityRequestKind,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        if kind == UtilityRequestKind::SessionTitleTool {
            return self.generate_synthetic_tool_response(
                "session_title",
                HashMap::from([(
                    "session_title".to_string(),
                    serde_yaml::Value::String("Test session".to_string()),
                )]),
                client_format,
                streaming,
            );
        }

        let text = match kind {
            // The request pins a strict `json_schema`, so plain prose would
            // trip the agent's own "failed to apply generated title" path.
            UtilityRequestKind::StructuredTitle => r#"{"title":"Test session"}"#,
            UtilityRequestKind::Title
                if client_format == crate::converters::ApiFormat::Anthropic =>
            {
                r#"{"title":"Test session"}"#
            }
            UtilityRequestKind::Title | UtilityRequestKind::SessionTitleTool => "Test session",
            UtilityRequestKind::Summary => "Summary generated.",
            UtilityRequestKind::ContinuationPrompt => "Continue the conversation.",
            UtilityRequestKind::Classification => "none",
        };
        self.generate_synthetic_text_response(text, client_format, streaming)
    }

    /// Generate a minimal response to keep client connection alive before scenario starts
    fn generate_minimal_response(
        &self,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        if streaming {
            return self.generate_streaming_response(
                AggregatedResponse {
                    assistant_text: String::new(),
                    tool_calls: Vec::new(),
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                client_format,
            );
        }

        match client_format {
            crate::converters::ApiFormat::Anthropic => {
                let content = vec![serde_json::json!({
                    "type": "text",
                    "text": ""
                })];

                let payload = serde_json::json!({
                    "id": format!("msg_{}", Uuid::new_v4()),
                    "type": "message",
                    "role": "assistant",
                    "model": ah_domain_types::model_defaults::ANTHROPIC,
                    "content": content,
                    "stop_reason": "end_turn",
                    "stop_sequence": null,
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0
                    }
                });

                Ok(ProxyResponse {
                    status: 200,
                    payload,
                    headers: HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
            crate::converters::ApiFormat::OpenAI => {
                let payload = serde_json::json!({
                    "id": format!("chatcmpl-{}", Uuid::new_v4()),
                    "object": "chat.completion",
                    "created": chrono::Utc::now().timestamp(),
                    "model": ah_domain_types::model_defaults::OPENAI,
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": null
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 0,
                        "completion_tokens": 0,
                        "total_tokens": 0
                    }
                });

                Ok(ProxyResponse {
                    status: 200,
                    payload,
                    headers: HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
            crate::converters::ApiFormat::OpenAIResponses => {
                let payload = serde_json::json!({
                    "id": format!("resp-{}", Uuid::new_v4()),
                    "object": "response",
                    "created": chrono::Utc::now().timestamp(),
                    "model": ah_domain_types::model_defaults::OPENAI,
                    "status": "completed",
                    "output": [{
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": ""
                        }]
                    }],
                    "usage": {
                        "prompt_tokens": 0,
                        "completion_tokens": 0,
                        "total_tokens": 0
                    }
                });

                Ok(ProxyResponse {
                    status: 200,
                    payload,
                    headers: HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
        }
    }

    /// Generate a session load response (successful session restore)
    fn generate_session_load_response(
        &self,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        if streaming {
            return self.generate_synthetic_text_response(
                "Session loaded successfully",
                client_format,
                true,
            );
        }

        match client_format {
            crate::converters::ApiFormat::Anthropic => {
                let content = vec![serde_json::json!({
                    "type": "text",
                    "text": "Session loaded successfully"
                })];

                let payload = serde_json::json!({
                    "id": format!("msg_{}", Uuid::new_v4()),
                    "type": "message",
                    "role": "assistant",
                    "model": ah_domain_types::model_defaults::ANTHROPIC,
                    "content": content,
                    "stop_reason": "end_turn",
                    "stop_sequence": null,
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 5
                    }
                });

                Ok(ProxyResponse {
                    status: 200,
                    payload,
                    headers: HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
            crate::converters::ApiFormat::OpenAI => {
                let payload = serde_json::json!({
                    "id": format!("chatcmpl-{}", Uuid::new_v4()),
                    "object": "chat.completion",
                    "created": chrono::Utc::now().timestamp(),
                    "model": ah_domain_types::model_defaults::OPENAI,
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "Session loaded successfully"
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 0,
                        "completion_tokens": 5,
                        "total_tokens": 5
                    }
                });

                Ok(ProxyResponse {
                    status: 200,
                    payload,
                    headers: HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
            crate::converters::ApiFormat::OpenAIResponses => {
                let payload = serde_json::json!({
                    "id": format!("resp-{}", Uuid::new_v4()),
                    "object": "response",
                    "created": chrono::Utc::now().timestamp(),
                    "model": ah_domain_types::model_defaults::OPENAI,
                    "status": "completed",
                    "output": [{
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": "Session loaded successfully"
                        }]
                    }],
                    "usage": {
                        "prompt_tokens": 0,
                        "completion_tokens": 5,
                        "total_tokens": 5
                    }
                });

                Ok(ProxyResponse {
                    status: 200,
                    payload,
                    headers: HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
        }
    }

    fn generate_synthetic_text_response(
        &self,
        text: &str,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        let aggregate = AggregatedResponse {
            assistant_text: text.to_string(),
            tool_calls: Vec::new(),
            thinking_steps: Vec::new(),
            usage: None,
            hold_ms: None,
        };
        if streaming {
            self.generate_streaming_response(aggregate, client_format)
        } else {
            self.generate_api_response(aggregate, client_format)
        }
    }

    fn generate_synthetic_tool_response(
        &self,
        tool_name: &str,
        args: HashMap<String, serde_yaml::Value>,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        let aggregate = AggregatedResponse {
            assistant_text: String::new(),
            tool_calls: vec![ToolCall {
                id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                name: tool_name.to_string(),
                args,
            }],
            thinking_steps: Vec::new(),
            usage: None,
            hold_ms: None,
        };
        if streaming {
            self.generate_streaming_response(aggregate, client_format)
        } else {
            self.generate_api_response(aggregate, client_format)
        }
    }

    /// Convert response element to response part
    fn response_element_to_response_part(&self, element: &ResponseElement) -> Result<ResponsePart> {
        match element {
            ResponseElement::Think { think: steps } => Ok(ResponsePart::Think(steps.clone())),
            ResponseElement::AgentToolUse {
                agent_tool_use: tool_data,
            } => Ok(ResponsePart::ToolUse(tool_data.clone())),
            ResponseElement::ToolResult { tool_result } => {
                Ok(ResponsePart::ToolResult(tool_result.clone()))
            }
            ResponseElement::Error { error } => {
                // Error elements within llmResponse should generate error responses
                Err(Error::Scenario {
                    message: format!("LLM API error: {} - {}", error.error_type, error.message),
                })
            }
            ResponseElement::AgentEdits {
                agent_edits: edit_data,
            } => Ok(ResponsePart::FileEdit(edit_data.clone())),
            ResponseElement::Assistant { assistant: steps } => {
                Ok(ResponsePart::Assistant(steps.clone()))
            }
            ResponseElement::AgentPlan { agent_plan: _ } => {
                // Agent plan elements might need special handling
                // For now, we'll ignore them in the response
                Ok(ResponsePart::Assistant(vec![]))
            }
            ResponseElement::Usage { usage } => Ok(ResponsePart::Usage(*usage)),
            ResponseElement::Hold { hold } => Ok(ResponsePart::Hold(hold.ms)),
        }
    }

    /// Process collected response parts into assistant text and tool calls
    fn process_response_parts(
        &self,
        response_parts: Vec<ResponsePart>,
        request: Option<&ProxyRequest>,
    ) -> Result<AggregatedResponse> {
        let mut aggregate = AggregatedResponse::default();

        for part in response_parts {
            match part {
                ResponsePart::Think(steps) => {
                    aggregate.thinking_steps.extend(steps);
                }
                ResponsePart::Assistant(steps) => {
                    for step in steps {
                        let text =
                            extract_text_from_content_block(&step.content).unwrap_or_else(|| {
                                serde_yaml::to_string(&step.content).unwrap_or_default()
                            });
                        // One role definition answers for N siblings, so its
                        // scripted words can name the sibling they are for.
                        let text =
                            self.resolve_runtime(&self.resolve_match_captures(&text)?, request)?;
                        if !aggregate.assistant_text.is_empty() && !text.is_empty() {
                            aggregate.assistant_text.push('\n');
                        }
                        aggregate.assistant_text.push_str(&text);
                    }
                }
                ResponsePart::ToolUse(tool_data) => {
                    let tool_data = self.resolve_tool_use_dynamic_args(tool_data, request)?;
                    let call = self.map_response_tool_call(&tool_data, request);
                    if let Some(call) = call {
                        aggregate.tool_calls.push(call);
                    }
                }
                ResponsePart::Hold(ms) => {
                    aggregate.hold_ms = Some(aggregate.hold_ms.unwrap_or(0).max(ms));
                }
                ResponsePart::ToolResult(_result_data) => {
                    // Tool results are handled by the client/agent, not the mock server
                    // They appear as user messages in subsequent turns
                    // For now, we skip them in response generation
                }
                ResponsePart::Usage(usage) => {
                    // A turn has ONE cost. When several `usage` elements land in
                    // one API response — which happens when a scripted text turn
                    // is bundled with the tool use that follows it — the counts
                    // add, because the response really did carry both turns.
                    let merged = aggregate.usage.get_or_insert_with(TokenUsage::default);
                    let add = |left: Option<u32>, right: Option<u32>| match (left, right) {
                        (Some(left), Some(right)) => Some(left.saturating_add(right)),
                        (left, right) => left.or(right),
                    };
                    merged.input_tokens = add(merged.input_tokens, usage.input_tokens);
                    merged.output_tokens = add(merged.output_tokens, usage.output_tokens);
                    merged.total_tokens = add(merged.total_tokens, usage.total_tokens);
                    merged.cache_read_tokens =
                        add(merged.cache_read_tokens, usage.cache_read_tokens);
                    merged.cache_write_tokens =
                        add(merged.cache_write_tokens, usage.cache_write_tokens);
                    merged.cache_write_5m_tokens =
                        add(merged.cache_write_5m_tokens, usage.cache_write_5m_tokens);
                    merged.cache_write_1h_tokens =
                        add(merged.cache_write_1h_tokens, usage.cache_write_1h_tokens);
                }
                ResponsePart::FileEdit(edit_data) => {
                    // Convert AgentEditsData to list of file edit specs
                    let specs: Vec<FileEditSpec> = match &edit_data {
                        AgentEditsData::Extended(ext) => ext.files.clone(),
                        AgentEditsData::Simple(simple) => vec![FileEditSpec {
                            path: simple.path.clone(),
                            content: None,
                            mode: None,
                            lines_added: simple.lines_added,
                            lines_removed: simple.lines_removed,
                        }],
                    };

                    // A path or body the CALLER chose is read back off the live
                    // prompt (`${prompt_between:…}`). An orchestration loop
                    // names a per-round output path inside a temporary
                    // workspace, which no scenario can spell out in advance —
                    // and without this the only way to script that step is to
                    // mock the agent instead of the provider.
                    let specs = specs
                        .into_iter()
                        .map(|spec| -> Result<FileEditSpec> {
                            Ok(FileEditSpec {
                                path: self.resolve_response_placeholders(&spec.path, request)?,
                                content: spec
                                    .content
                                    .as_deref()
                                    .map(|body| self.resolve_response_placeholders(body, request))
                                    .transpose()?,
                                ..spec
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;

                    // AntiGravity's native command validator requires an
                    // absolute active-workspace Cwd. A REST-provisioned
                    // worktree can differ from the root known when the proxy
                    // was spawned, so derive a request-scoped profile from the
                    // client's live workspace declaration.
                    let live_tool_profiles = if self.agent_type
                        == tool_profiles::AgentSoftware::AntiGravity
                    {
                        let workspace_root = request
                            .and_then(antigravity_workspace_root_from_request)
                            .ok_or_else(|| Error::Scenario {
                                message: "AntiGravity file edit requires an absolute active workspace in the live request"
                                    .to_string(),
                            })?;
                        Some(tool_profiles::ToolProfiles::with_workspace_root(
                            workspace_root,
                        ))
                    } else {
                        None
                    };
                    let active_tool_profiles =
                        live_tool_profiles.as_ref().unwrap_or(self.tool_profiles.as_ref());

                    // Generate a tool call for each file edit
                    for spec in specs {
                        let mut args = HashMap::new();
                        args.insert(
                            "path".to_string(),
                            serde_yaml::Value::String(spec.path.clone()),
                        );
                        args.insert(
                            "linesAdded".to_string(),
                            serde_yaml::Value::Number(serde_yaml::Number::from(
                                spec.lines_added as u64,
                            )),
                        );
                        args.insert(
                            "linesRemoved".to_string(),
                            serde_yaml::Value::Number(serde_yaml::Number::from(
                                spec.lines_removed as u64,
                            )),
                        );
                        if let Some(content) = &spec.content {
                            args.insert(
                                "content".to_string(),
                                serde_yaml::Value::String(content.clone()),
                            );
                        }

                        if let Some(call) = active_tool_profiles.map_tool_call_for_declared(
                            self.agent_type,
                            "agentEdits",
                            &args,
                            None,
                            &self.declared_tools,
                        ) {
                            aggregate.tool_calls.push(call);
                        } else {
                            aggregate.tool_calls.push(ToolCall {
                                id: format!("call_{}", uuid::Uuid::new_v4()),
                                name: "edit_file".to_string(),
                                args,
                            });
                        }
                    }
                }
            }
        }

        Ok(aggregate)
    }

    /// Preserve established scenario-to-native mappings first, then pass
    /// through an otherwise unknown tool when the live request declared that
    /// exact name. This supports third-party custom tools without adding them
    /// to an agent-family profile or changing existing argument reconciliation.
    fn map_response_tool_call(
        &self,
        tool_data: &ToolUseData,
        request: Option<&ProxyRequest>,
    ) -> Option<ToolCall> {
        // `verbatim: true` (Scenario-Format.md, `agentToolUse`): the model
        // asks for exactly this tool with exactly these arguments, whether or
        // not the agent offered it, so neither the profile nor the agent's
        // declared tools may rename it or drop it.
        if tool_data.verbatim {
            return Some(ToolCall {
                id: tool_data
                    .tool_call_id
                    .clone()
                    .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4())),
                name: tool_data.tool_name.clone(),
                args: tool_data.args.clone(),
            });
        }
        let request_scoped_profiles = (self.agent_type
            == tool_profiles::AgentSoftware::AntiGravity)
            .then(|| request.and_then(antigravity_workspace_root_from_request))
            .flatten()
            .map(tool_profiles::ToolProfiles::with_workspace_root);
        let profiles = request_scoped_profiles.as_ref().unwrap_or(self.tool_profiles.as_ref());

        profiles
            .map_tool_call_for_declared(
                self.agent_type,
                &tool_data.tool_name,
                &tool_data.args,
                tool_data.tool_call_id.as_deref(),
                &self.declared_tools,
            )
            .or_else(|| {
                self.declared_tools.contains(&tool_data.tool_name).then(|| ToolCall {
                    id: tool_data
                        .tool_call_id
                        .clone()
                        .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4())),
                    name: tool_data.tool_name.clone(),
                    args: tool_data.args.clone(),
                })
            })
    }

    fn is_freeform_tool(&self, tool_name: &str) -> bool {
        matches!(tool_name, "apply_patch" | "js_repl")
            || self.declared_custom_tools.contains(tool_name)
    }

    fn resolve_tool_use_dynamic_args(
        &self,
        mut tool_data: ToolUseData,
        request: Option<&ProxyRequest>,
    ) -> Result<ToolUseData> {
        tool_data.args = tool_data
            .args
            .into_iter()
            .map(|(key, value)| {
                self.resolve_dynamic_yaml_value(value, request).map(|resolved| (key, resolved))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        Ok(tool_data)
    }

    fn resolve_dynamic_yaml_value(
        &self,
        value: serde_yaml::Value,
        request: Option<&ProxyRequest>,
    ) -> Result<serde_yaml::Value> {
        match value {
            serde_yaml::Value::String(text) => self.resolve_dynamic_yaml_string(text, request),
            serde_yaml::Value::Sequence(items) => Ok(serde_yaml::Value::Sequence(
                items
                    .into_iter()
                    .map(|item| self.resolve_dynamic_yaml_value(item, request))
                    .collect::<Result<Vec<_>>>()?,
            )),
            serde_yaml::Value::Mapping(mapping) => {
                let mut resolved = serde_yaml::Mapping::new();
                for (key, value) in mapping {
                    resolved.insert(key, self.resolve_dynamic_yaml_value(value, request)?);
                }
                Ok(serde_yaml::Value::Mapping(resolved))
            }
            other => Ok(other),
        }
    }

    fn resolve_dynamic_yaml_string(
        &self,
        text: String,
        request: Option<&ProxyRequest>,
    ) -> Result<serde_yaml::Value> {
        let text = self.resolve_match_captures(&text)?;
        let Some(call_id) =
            text.strip_prefix("${spawn_agent_id:").and_then(|rest| rest.strip_suffix('}'))
        else {
            return Ok(serde_yaml::Value::String(
                self.resolve_runtime(&text, request)?,
            ));
        };
        if let Some(agent_id) =
            request.and_then(|request| spawn_agent_id_from_request(request, call_id))
        {
            return Ok(serde_yaml::Value::String(agent_id));
        }
        let agent_id = self
            .spawn_agent_ids
            .get(call_id)
            .cloned()
            .ok_or_else(|| Error::Scenario {
                message: format!(
                    "Cannot resolve scenario placeholder `${{spawn_agent_id:{call_id}}}` from current request or cached spawn output"
                ),
            })?;
        Ok(serde_yaml::Value::String(agent_id))
    }

    /// Generate API response based on format (implements coalescing rules)
    fn generate_api_response(
        &self,
        aggregate: AggregatedResponse,
        client_format: crate::converters::ApiFormat,
    ) -> Result<ProxyResponse> {
        if let (Some(kind), crate::converters::ApiFormat::OpenAIResponses) =
            (self.remote_compaction, client_format)
        {
            return Ok(remote_compaction_response(
                kind,
                &aggregate.assistant_text,
                aggregate.usage.as_ref(),
                false,
            ));
        }
        // The hold is served by the transport, not part of the response body.
        let AggregatedResponse {
            assistant_text,
            tool_calls,
            thinking_steps,
            usage,
            hold_ms: _,
        } = aggregate;

        match client_format {
            crate::converters::ApiFormat::Anthropic => self.generate_anthropic_response(
                assistant_text,
                tool_calls,
                thinking_steps,
                usage.as_ref(),
            ),
            crate::converters::ApiFormat::OpenAI => {
                self.generate_openai_response(assistant_text, tool_calls, usage.as_ref())
            }
            crate::converters::ApiFormat::OpenAIResponses => {
                self.generate_openai_responses_response(assistant_text, tool_calls, usage.as_ref())
            }
        }
    }

    /// Generate OpenAI format response (thinking kept internal, text + tool_calls in assistant message)
    fn generate_openai_response(
        &self,
        assistant_text: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<&TokenUsage>,
    ) -> Result<ProxyResponse> {
        let (input_tokens, output_tokens, total_tokens) = usage_counts(usage, DEFAULT_USAGE);
        let has_tool_calls = !tool_calls.is_empty();
        let mut choices = Vec::new();
        let mut message = serde_json::json!({
            "role": "assistant",
            "content": assistant_text
        });

        if has_tool_calls {
            let openai_tool_calls: Vec<serde_json::Value> = tool_calls
                .into_iter()
                .map(|call| {
                    serde_json::json!({
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.name,
                            "arguments": serde_json::to_string(&call.args).unwrap_or_default()
                        }
                    })
                })
                .collect();

            message["tool_calls"] = serde_json::Value::Array(openai_tool_calls);
        } else {
            // Remove tool_calls field if empty
            message.as_object_mut().unwrap().remove("tool_calls");
        }

        choices.push(serde_json::json!({
            "index": 0,
            "message": message,
            "finish_reason": if has_tool_calls { "tool_calls" } else { "stop" }
        }));

        let mut payload = serde_json::json!({
            "id": format!("chatcmpl-{}", Uuid::new_v4()),
            "object": "chat.completion",
            "created": Utc::now().timestamp(),
            "model": ah_domain_types::model_defaults::OPENAI,
            "choices": choices,
            "usage": {
                "prompt_tokens": input_tokens,
                "completion_tokens": output_tokens,
                "total_tokens": total_tokens
            }
        });

        apply_scripted_cache_usage(&mut payload["usage"], usage, UsageWire::OpenAi);
        Ok(ProxyResponse {
            status: 200,
            payload,
            headers: HashMap::new(),
            sse_data: None,
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        })
    }

    /// Generate Anthropic format response (thinking + text + tool_calls as content blocks)
    fn generate_anthropic_response(
        &self,
        assistant_text: String,
        tool_calls: Vec<ToolCall>,
        thinking_steps: Vec<ThinkingStep>,
        usage: Option<&TokenUsage>,
    ) -> Result<ProxyResponse> {
        let (input_tokens, output_tokens, _) = usage_counts(usage, DEFAULT_USAGE);
        let mut content = Vec::new();
        let stop_reason = if tool_calls.is_empty() {
            "end_turn"
        } else {
            "tool_use"
        };

        for step in thinking_steps {
            content.push(serde_json::json!({
                "type": "thinking",
                "thinking": step.content.clone(),
            }));
        }

        // Add text content if present
        if !assistant_text.is_empty() {
            content.push(serde_json::json!({
                "type": "text",
                "text": assistant_text
            }));
        }

        // Add tool use blocks
        for call in tool_calls.into_iter() {
            content.push(serde_json::json!({
                "type": "tool_use",
                "id": call.id,
                "name": call.name,
                "input": call.args
            }));
        }

        let mut payload = serde_json::json!({
            "id": format!("msg_{}", Uuid::new_v4()),
            "type": "message",
            "role": "assistant",
            "model": ah_domain_types::model_defaults::ANTHROPIC,
            "content": content,
            "stop_reason": stop_reason,
            "stop_sequence": null,
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens
            }
        });

        apply_scripted_cache_usage(&mut payload["usage"], usage, UsageWire::Anthropic);
        Ok(ProxyResponse {
            status: 200,
            payload,
            headers: HashMap::new(),
            sse_data: None,
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        })
    }

    /// Generate OpenAI Responses API payload
    fn generate_openai_responses_response(
        &self,
        assistant_text: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<&TokenUsage>,
    ) -> Result<ProxyResponse> {
        let (input_tokens, output_tokens, total_tokens) = usage_counts(usage, DEFAULT_USAGE);
        let mut output_items = Vec::new();

        if !assistant_text.is_empty() || tool_calls.is_empty() {
            let mut content_parts = Vec::new();
            if !assistant_text.is_empty() {
                content_parts.push(serde_json::json!({
                    "type": "output_text",
                    "text": assistant_text,
                }));
            }

            output_items.push(serde_json::json!({
                "type": "message",
                "id": format!("msg_{}", Uuid::new_v4().simple()),
                "role": "assistant",
                "status": "completed",
                "content": content_parts,
            }));
        }

        for call in tool_calls.into_iter() {
            output_items.push(self.openai_responses_tool_output_item(call));
        }

        let mut payload = serde_json::json!({
            "id": format!("resp-{}", Uuid::new_v4()),
            "object": "response",
            "created": Utc::now().timestamp(),
            "model": ah_domain_types::model_defaults::OPENAI,
            "status": "completed",
            "output": output_items,
            "usage": {
                "prompt_tokens": input_tokens,
                "completion_tokens": output_tokens,
                "total_tokens": total_tokens,
                "input_tokens": input_tokens,
                "output_tokens": output_tokens
            }
        });

        apply_scripted_cache_usage(&mut payload["usage"], usage, UsageWire::OpenAi);
        Ok(ProxyResponse {
            status: 200,
            payload,
            headers: HashMap::new(),
            sse_data: None,
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        })
    }

    fn openai_responses_tool_output_item(&self, tool_call: ToolCall) -> serde_json::Value {
        if self.is_freeform_tool(&tool_call.name) {
            let id = tool_call.id;
            let name = tool_call.name;
            let input = tool_call
                .args
                .get("patch")
                .and_then(|value| match value {
                    serde_yaml::Value::String(text) => Some(text.clone()),
                    _ => None,
                })
                .or_else(|| {
                    tool_call.args.values().find_map(|value| match value {
                        serde_yaml::Value::String(text) => Some(text.clone()),
                        _ => None,
                    })
                })
                .unwrap_or_default();

            serde_json::json!({
                "type": "custom_tool_call",
                "id": id.clone(),
                "call_id": id,
                "name": name,
                "status": "completed",
                "input": input,
            })
        } else {
            let id = tool_call.id;
            let name = tool_call.name;
            serde_json::json!({
                "type": "function_call",
                "id": id.clone(),
                "call_id": id,
                "name": name,
                "status": "completed",
                "arguments": serde_json::to_string(&tool_call.args).unwrap_or_default(),
            })
        }
    }

    /// Answer a scripted `error` element.
    ///
    /// `parts_before` is the output the same `llmResponse` scripts before the
    /// error. An `inStream` error for a streaming OpenAI Responses client is
    /// delivered the way the provider delivers a mid-stream failure: a `200`
    /// event stream carrying that output followed by `response.failed`
    /// (`specs/Scenario-Format.md` § error). Every other error is an HTTP
    /// error status and the earlier parts are not sent.
    fn generate_scripted_error(
        &self,
        error_data: ErrorData,
        parts_before: Vec<ResponsePart>,
        request: Option<&ProxyRequest>,
        client_format: crate::converters::ApiFormat,
        streaming: bool,
    ) -> Result<ProxyResponse> {
        if !(error_data.in_stream
            && streaming
            && client_format == crate::converters::ApiFormat::OpenAIResponses)
        {
            return self.generate_error_response(error_data, client_format);
        }
        let aggregated = self.process_response_parts(parts_before, request)?;
        let mut response = self.generate_streaming_response(aggregated, client_format)?;
        let sse = response.sse_data.take().unwrap_or_default();
        response.sse_data = Some(responses_stream_failed_instead_of_completed(
            &sse,
            &error_data,
        ));
        Ok(response)
    }

    /// Generate error response from error data
    fn generate_error_response(
        &self,
        error_data: ErrorData,
        client_format: crate::converters::ApiFormat,
    ) -> Result<ProxyResponse> {
        let status_code = error_data.status_code.unwrap_or(400);
        let mut headers = HashMap::new();

        if let Some(retry_after) = error_data.retry_after_seconds {
            headers.insert("retry-after".to_string(), retry_after.to_string());
        }

        let payload = match client_format {
            crate::converters::ApiFormat::Anthropic => {
                serde_json::json!({
                    "type": "error",
                    "error": {
                        "type": error_data.error_type,
                        "message": error_data.message
                    }
                })
            }
            crate::converters::ApiFormat::OpenAI
            | crate::converters::ApiFormat::OpenAIResponses => {
                let mut payload = serde_json::json!({
                    "error": {
                        "type": error_data.error_type,
                        "message": error_data.message,
                        "details": error_data.details
                    }
                });
                // OpenAI clients (Codex among them) classify a failure by
                // `error.code`, so a scripted code is carried there.
                if let Some(code) = &error_data.code {
                    payload["error"]["code"] = serde_json::json!(code);
                }
                payload
            }
        };

        Ok(ProxyResponse {
            status: status_code,
            payload,
            headers,
            sse_data: None,
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        })
    }

    /// Generate streaming response with SSE events
    fn generate_streaming_response(
        &self,
        aggregate: AggregatedResponse,
        client_format: crate::converters::ApiFormat,
    ) -> Result<ProxyResponse> {
        if let (Some(kind), crate::converters::ApiFormat::OpenAIResponses) =
            (self.remote_compaction, client_format)
        {
            return Ok(remote_compaction_response(
                kind,
                &aggregate.assistant_text,
                aggregate.usage.as_ref(),
                true,
            ));
        }
        // The hold is served by the transport, not part of the response body.
        let AggregatedResponse {
            assistant_text,
            tool_calls,
            thinking_steps,
            usage,
            hold_ms: _,
        } = aggregate;
        let usage = usage.as_ref();
        let (input_tokens, output_tokens, total_tokens) = usage_counts(usage, DEFAULT_USAGE);
        // Anthropic's `message_delta` reports the turn's cumulative output, and
        // the literal there was never the same as the one on `message_start`.
        // A SCRIPTED turn has one cost, so when the scenario states it both
        // blocks report it; only the unscripted default keeps the old split.
        let (delta_input_tokens, delta_output_tokens) = match usage {
            Some(_) => (input_tokens, output_tokens),
            None => {
                let (input, output, _) = usage_counts(None, DEFAULT_STREAM_DELTA_USAGE);
                (input, output)
            }
        };

        let mut sse_events = Vec::new();

        match client_format {
            crate::converters::ApiFormat::Anthropic => {
                let stop_reason = if tool_calls.is_empty() {
                    "end_turn"
                } else {
                    "tool_use"
                };

                // Generate message_start
                let mut message_start = serde_json::json!({
                    "type": "message_start",
                    "message": {
                        "id": format!("msg_{}", uuid::Uuid::new_v4()),
                        "type": "message",
                        "role": "assistant",
                        "model": ah_domain_types::model_defaults::ANTHROPIC,
                        "content": [],
                        "stop_reason": null,
                        "stop_sequence": null,
                        "usage": {
                            "input_tokens": input_tokens,
                            "output_tokens": output_tokens
                        }
                    }
                });
                apply_scripted_cache_usage(
                    &mut message_start["message"]["usage"],
                    usage,
                    UsageWire::Anthropic,
                );
                sse_events.push(format!("event: message_start\ndata: {}\n\n", message_start));

                // Generate thinking blocks if present
                for (thinking_idx, thinking_step) in thinking_steps.iter().enumerate() {
                    // Content block start for thinking
                    let content_block_start = serde_json::json!({
                        "type": "content_block_start",
                        "index": thinking_idx,
                        "content_block": {
                            "type": "thinking",
                            "thinking": ""
                        }
                    });
                    sse_events.push(format!(
                        "event: content_block_start\ndata: {}\n\n",
                        content_block_start
                    ));

                    // Content block deltas for thinking text (realistic chunking)
                    let chunks = self.chunk_text(&thinking_step.content, client_format);
                    for chunk in chunks {
                        let content_block_delta = serde_json::json!({
                            "type": "content_block_delta",
                            "index": thinking_idx,
                            "delta": {
                                "type": "thinking_delta",
                                "thinking": chunk
                            }
                        });
                        sse_events.push(format!(
                            "event: content_block_delta\ndata: {}\n\n",
                            content_block_delta
                        ));
                    }

                    // Content block stop
                    let content_block_stop = serde_json::json!({
                        "type": "content_block_stop",
                        "index": thinking_idx
                    });
                    sse_events.push(format!(
                        "event: content_block_stop\ndata: {}\n\n",
                        content_block_stop
                    ));
                }

                // Calculate the starting index for text content after thinking blocks
                let text_start_index = thinking_steps.len();

                // Generate assistant text blocks if present
                if !assistant_text.is_empty() {
                    let content_block_start = serde_json::json!({
                        "type": "content_block_start",
                        "index": text_start_index,
                        "content_block": {
                            "type": "text",
                            "text": ""
                        }
                    });
                    sse_events.push(format!(
                        "event: content_block_start\ndata: {}\n\n",
                        content_block_start
                    ));

                    // Content block deltas for assistant text (realistic chunking)
                    let chunks = self.chunk_text(&assistant_text, client_format);
                    for chunk in chunks {
                        let content_block_delta = serde_json::json!({
                            "type": "content_block_delta",
                            "index": text_start_index,
                            "delta": {
                                "type": "text_delta",
                                "text": chunk
                            }
                        });
                        sse_events.push(format!(
                            "event: content_block_delta\ndata: {}\n\n",
                            content_block_delta
                        ));
                    }

                    // Content block stop
                    let content_block_stop = serde_json::json!({
                        "type": "content_block_stop",
                        "index": text_start_index
                    });
                    sse_events.push(format!(
                        "event: content_block_stop\ndata: {}\n\n",
                        content_block_stop
                    ));
                }

                // Generate tool calls if present
                for (i, tool_call) in tool_calls.iter().enumerate() {
                    let tool_index = if thinking_steps.is_empty() && assistant_text.is_empty() {
                        i
                    } else if thinking_steps.is_empty() || assistant_text.is_empty() {
                        thinking_steps.len() + (if assistant_text.is_empty() { 0 } else { 1 })
                    } else {
                        thinking_steps.len() + 1
                    } + i;
                    let content_block_start = serde_json::json!({
                        "type": "content_block_start",
                        "index": tool_index,
                        "content_block": {
                            "type": "tool_use",
                            "id": tool_call.id,
                            "name": tool_call.name,
                            "input": {}
                        }
                    });
                    sse_events.push(format!(
                        "event: content_block_start\ndata: {}\n\n",
                        content_block_start
                    ));

                    // Send tool input as input_json_delta events.
                    // Claude Code (and other streaming clients) parse tool inputs
                    // from delta events, NOT from content_block_start.input.
                    let input_json = serde_json::to_string(
                        &serde_json::to_value(&tool_call.args).unwrap_or(serde_json::json!({})),
                    )
                    .unwrap_or_else(|_| "{}".to_string());
                    let input_delta = serde_json::json!({
                        "type": "content_block_delta",
                        "index": tool_index,
                        "delta": {
                            "type": "input_json_delta",
                            "partial_json": input_json
                        }
                    });
                    sse_events.push(format!(
                        "event: content_block_delta\ndata: {}\n\n",
                        input_delta
                    ));

                    let content_block_stop = serde_json::json!({
                        "type": "content_block_stop",
                        "index": tool_index
                    });
                    sse_events.push(format!(
                        "event: content_block_stop\ndata: {}\n\n",
                        content_block_stop
                    ));
                }

                // Final message delta
                let message_delta = serde_json::json!({
                    "type": "message_delta",
                    "delta": {
                        "stop_reason": stop_reason,
                        "stop_sequence": null,
                        "usage": {
                            "input_tokens": delta_input_tokens,
                            "output_tokens": delta_output_tokens
                        }
                    },
                    "usage": {
                        "input_tokens": delta_input_tokens,
                        "output_tokens": delta_output_tokens
                    }
                });
                sse_events.push(format!("event: message_delta\ndata: {}\n\n", message_delta));

                // Message stop
                let message_stop = serde_json::json!({
                    "type": "message_stop"
                });
                sse_events.push(format!("event: message_stop\ndata: {}\n\n", message_stop));
            }
            crate::converters::ApiFormat::OpenAI => {
                // For OpenAI, streaming is simpler - just text deltas
                // OpenAI doesn't expose thinking in streaming responses.
                //
                // The chat-completion `id` and `created` timestamp MUST be
                // STABLE across every chunk of a single streaming completion.
                // Real OpenAI always reuses the same `chatcmpl-…` id + `created`
                // for all chunks; strict SSE clients group deltas by that id and
                // treat a changed id as a NEW choice stream. github-copilot-cli
                // 1.0.40's parser does exactly this: with a fresh uuid per chunk
                // it never sees a finish_reason attached to the id that carried
                // the content/tool-call deltas and rejects the stream with
                // "StreamingErrorRetryProcessor: Non-API error detected: missing
                // finish_reason for choice 0" (verified under a PTY against the
                // real CLI). A single stable id fixes Copilot BYOK while
                // remaining valid generic OpenAI — Codex uses OpenAIResponses and
                // qwen/gemini flow through their own converters, so this branch's
                // shape change does not affect them.
                let completion_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
                let created = chrono::Utc::now().timestamp();

                // Create the choice structure
                let choice = serde_json::json!({
                    "index": 0,
                    "delta": {
                        "role": "assistant",
                        "content": null
                    },
                    "finish_reason": null
                });

                let chunk = serde_json::json!({
                    "id": completion_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": ah_domain_types::model_defaults::OPENAI,
                    "choices": [choice]
                });
                sse_events.push(format!("data: {}\n\n", chunk));

                // Send content chunks (realistic chunking)
                let chunks = self.chunk_text(&assistant_text, client_format);
                for chunk_text in chunks {
                    let choice = serde_json::json!({
                        "index": 0,
                        "delta": {
                            "content": chunk_text
                        },
                        "finish_reason": null
                    });

                    let chunk = serde_json::json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": ah_domain_types::model_defaults::OPENAI,
                        "choices": [choice]
                    });
                    sse_events.push(format!("data: {}\n\n", chunk));
                }

                // Stream tool calls if present (OpenAI streaming format)
                // Each tool call is sent as delta chunks with tool_calls array.
                // First chunk introduces the tool with name, subsequent chunks
                // stream the arguments.
                for (tc_idx, tool_call) in tool_calls.iter().enumerate() {
                    let args_json = serde_json::to_string(
                        &serde_json::to_value(&tool_call.args).unwrap_or(serde_json::json!({})),
                    )
                    .unwrap_or_else(|_| "{}".to_string());

                    // First chunk: introduce tool call with function name
                    let choice = serde_json::json!({
                        "index": 0,
                        "delta": {
                            "tool_calls": [{
                                "index": tc_idx,
                                "id": &tool_call.id,
                                "type": "function",
                                "function": {
                                    "name": &tool_call.name,
                                    "arguments": ""
                                }
                            }]
                        },
                        "finish_reason": null
                    });
                    let chunk = serde_json::json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": ah_domain_types::model_defaults::OPENAI,
                        "choices": [choice]
                    });
                    sse_events.push(format!("data: {}\n\n", chunk));

                    // Stream arguments in chunks
                    let arg_chunks = self.chunk_text(&args_json, client_format);
                    for arg_chunk in arg_chunks {
                        let choice = serde_json::json!({
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": tc_idx,
                                    "function": {
                                        "arguments": arg_chunk
                                    }
                                }]
                            },
                            "finish_reason": null
                        });
                        let chunk = serde_json::json!({
                            "id": completion_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": ah_domain_types::model_defaults::OPENAI,
                            "choices": [choice]
                        });
                        sse_events.push(format!("data: {}\n\n", chunk));
                    }
                }

                // Final chunk with finish_reason
                let finish_reason = if tool_calls.is_empty() {
                    "stop"
                } else {
                    "tool_calls"
                };
                let choice = serde_json::json!({
                    "index": 0,
                    "delta": {},
                    "finish_reason": finish_reason
                });

                let mut chunk = serde_json::json!({
                            "id": completion_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": ah_domain_types::model_defaults::OPENAI,
                            "choices": [choice],
                    "usage": {
                        "prompt_tokens": input_tokens,
                        "completion_tokens": output_tokens,
                        "input_tokens": input_tokens,
                        "input_tokens_details": {
                            "cached_tokens": 0
                        },
                        "output_tokens": output_tokens,
                        "output_tokens_details": {
                            "reasoning_tokens": 0
                        },
                        "total_tokens": total_tokens
                    }
                });
                apply_scripted_cache_usage(&mut chunk["usage"], usage, UsageWire::OpenAi);
                sse_events.push(format!("data: {}\n\n", chunk));
                sse_events.push("data: [DONE]\n\n".to_string());
            }
            crate::converters::ApiFormat::OpenAIResponses => {
                // OpenAI Responses API uses a different SSE event format than Chat Completions.
                // Each event has: `event: <event_type>\ndata: {"type":"<event_type>", ...}\n\n`
                // See: https://platform.openai.com/docs/api-reference/responses-streaming
                // And: vendor/codex/codex-rs/core/tests/cli_responses_fixture.sse

                let response_id = format!("resp-{}", uuid::Uuid::new_v4());
                let created_at = chrono::Utc::now().timestamp();
                let mut completed_output_items = Vec::new();
                let mut sequence_number = 0u64;
                let mut push_event =
                    |sse_events: &mut Vec<String>,
                     event_name: &str,
                     mut event: serde_json::Value| {
                        if let Some(object) = event.as_object_mut() {
                            object.insert("sequence_number".to_string(), json!(sequence_number));
                            object.entry("response_id").or_insert_with(|| json!(&response_id));
                        }
                        sse_events.push(format!("event: {event_name}\ndata: {event}\n\n"));
                        sequence_number += 1;
                    };

                // 1. response.created / response.in_progress - Initial response lifecycle events.
                let created_event = serde_json::json!({
                    "type": "response.created",
                    "response": {
                        "id": &response_id,
                        "object": "response",
                        "created_at": created_at,
                        "model": ah_domain_types::model_defaults::OPENAI,
                        "status": "in_progress",
                        "output": []
                    }
                });
                push_event(&mut sse_events, "response.created", created_event);
                let in_progress_event = serde_json::json!({
                    "type": "response.in_progress",
                    "response": {
                        "id": &response_id,
                        "object": "response",
                        "created_at": created_at,
                        "model": ah_domain_types::model_defaults::OPENAI,
                        "status": "in_progress",
                        "output": []
                    }
                });
                push_event(&mut sse_events, "response.in_progress", in_progress_event);

                // 2. Stream text deltas if there's assistant text.
                // The Responses API streaming protocol requires the following
                // sequence before text deltas:
                //   response.output_item.added  (item_id, type=message)
                //   response.content_part.added  (content_index, type=output_text)
                //   response.output_text.delta   (repeated)
                //   response.content_part.done
                //   response.output_item.done
                let message_item_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
                let message_phase = (!tool_calls.is_empty()).then_some("commentary");
                if !assistant_text.is_empty() {
                    // 2a. output_item.added
                    let item_added = serde_json::json!({
                        "type": "response.output_item.added",
                        "output_index": 0,
                        "item": {
                            "id": &message_item_id,
                            "type": "message",
                            "role": "assistant",
                            "status": "in_progress",
                            "content": [],
                            "phase": message_phase
                        }
                    });
                    push_event(&mut sse_events, "response.output_item.added", item_added);

                    // 2b. content_part.added
                    let part_added = serde_json::json!({
                        "type": "response.content_part.added",
                        "item_id": &message_item_id,
                        "output_index": 0,
                        "content_index": 0,
                        "part": {
                            "type": "output_text",
                            "text": "",
                            "annotations": []
                        }
                    });
                    push_event(&mut sse_events, "response.content_part.added", part_added);

                    // 2c. Text deltas
                    let chunks = self.chunk_text(&assistant_text, client_format);
                    for chunk_text in chunks {
                        let delta_event = serde_json::json!({
                            "type": "response.output_text.delta",
                            "item_id": &message_item_id,
                            "output_index": 0,
                            "content_index": 0,
                            "delta": chunk_text
                        });
                        push_event(&mut sse_events, "response.output_text.delta", delta_event);
                    }

                    // 2d. response.output_text.done
                    let text_done = serde_json::json!({
                        "type": "response.output_text.done",
                        "item_id": &message_item_id,
                        "output_index": 0,
                        "content_index": 0,
                        "text": assistant_text
                    });
                    push_event(&mut sse_events, "response.output_text.done", text_done);

                    // 2e. content_part.done
                    let part_done = serde_json::json!({
                        "type": "response.content_part.done",
                        "item_id": &message_item_id,
                        "output_index": 0,
                        "content_index": 0,
                        "part": {
                            "type": "output_text",
                            "text": assistant_text,
                            "annotations": []
                        }
                    });
                    push_event(&mut sse_events, "response.content_part.done", part_done);
                }

                // 3. response.output_item.done - Emit completed message item
                // only when an assistant message was previously added. An
                // empty minimal Responses stream is represented by the final
                // response.completed event with an empty output list.
                if !assistant_text.is_empty() {
                    let item = serde_json::json!({
                        "id": &message_item_id,
                        "type": "message",
                        "role": "assistant",
                        "status": "completed",
                        "content": [{
                            "type": "output_text",
                            "text": assistant_text,
                            "annotations": []
                        }],
                        "phase": message_phase
                    });
                    let message_item = serde_json::json!({
                        "type": "response.output_item.done",
                        "output_index": 0,
                        "item": item
                    });
                    completed_output_items.push(item);
                    push_event(&mut sse_events, "response.output_item.done", message_item);
                }

                // 4. Emit tool calls
                for (i, tool_call) in tool_calls.iter().enumerate() {
                    let output_index = if assistant_text.is_empty() { i } else { i + 1 };
                    let is_freeform = self.is_freeform_tool(&tool_call.name);

                    if is_freeform {
                        // Freeform tool: emit as custom_tool_call
                        let item_id = format!("ctc_{}", uuid::Uuid::new_v4().simple());
                        let call_id = &tool_call.id;
                        let input_str = tool_call
                            .args
                            .get("patch")
                            .and_then(|v| match v {
                                serde_yaml::Value::String(s) => Some(s.clone()),
                                _ => None,
                            })
                            .or_else(|| {
                                tool_call.args.values().find_map(|v| match v {
                                    serde_yaml::Value::String(s) => Some(s.clone()),
                                    _ => None,
                                })
                            })
                            .unwrap_or_default();

                        let item = serde_json::json!({
                            "type": "custom_tool_call",
                            "id": &item_id,
                            "name": tool_call.name,
                            "call_id": call_id,
                            "status": "completed",
                            "input": input_str
                        });
                        let added = serde_json::json!({
                            "type": "response.output_item.added",
                            "output_index": output_index,
                            "item": {
                                "type": "custom_tool_call",
                                "id": &item_id,
                                "name": tool_call.name,
                                "call_id": call_id,
                                "status": "in_progress",
                                "input": ""
                            }
                        });
                        push_event(&mut sse_events, "response.output_item.added", added);
                        let done = serde_json::json!({
                            "type": "response.output_item.done",
                            "output_index": output_index,
                            "item": item
                        });
                        completed_output_items.push(item);
                        push_event(&mut sse_events, "response.output_item.done", done);
                    } else {
                        // Regular function call
                        let item_id = format!("fc_{}", uuid::Uuid::new_v4().simple());
                        let call_id = &tool_call.id;
                        let args_str = serde_json::to_string(&tool_call.args).unwrap_or_default();
                        let call_item = serde_json::json!({
                            "type": "function_call",
                            "id": &item_id,
                            "name": tool_call.name,
                            "call_id": call_id,
                            "status": "in_progress",
                            "arguments": ""
                        });
                        push_event(
                            &mut sse_events,
                            "response.output_item.added",
                            serde_json::json!({
                                "type": "response.output_item.added",
                                "output_index": output_index,
                                "item": call_item
                            }),
                        );
                        push_event(
                            &mut sse_events,
                            "response.function_call_arguments.delta",
                            serde_json::json!({
                                "type": "response.function_call_arguments.delta",
                                "item_id": &item_id,
                                "call_id": call_id,
                                "output_index": output_index,
                                "delta": args_str
                            }),
                        );
                        push_event(
                            &mut sse_events,
                            "response.function_call_arguments.done",
                            serde_json::json!({
                                "type": "response.function_call_arguments.done",
                                "item_id": &item_id,
                                "call_id": call_id,
                                "output_index": output_index,
                                "arguments": args_str
                            }),
                        );
                        let item = serde_json::json!({
                            "type": "function_call",
                            "id": &item_id,
                            "name": tool_call.name,
                            "call_id": call_id,
                            "status": "completed",
                            "arguments": args_str
                        });
                        let done = serde_json::json!({
                            "type": "response.output_item.done",
                            "output_index": output_index,
                            "item": item
                        });
                        completed_output_items.push(item);
                        push_event(&mut sse_events, "response.output_item.done", done);
                    }
                }

                // 5. response.completed - Final completion event with usage stats.
                // The terminal transport marker is `data: [DONE]`. Grok Build's
                // embedded Responses client rejects the non-standard
                // `response.done` event variant, so do not emit it.
                let mut completed_response = serde_json::json!({
                    "id": &response_id,
                    "object": "response",
                    "created_at": created_at,
                    "model": ah_domain_types::model_defaults::OPENAI,
                    "status": "completed",
                    "output": completed_output_items,
                    "usage": {
                        "input_tokens": input_tokens,
                        "input_tokens_details": {
                            "cached_tokens": 0
                        },
                        "output_tokens": output_tokens,
                        "output_tokens_details": {
                            "reasoning_tokens": 0
                        },
                        "total_tokens": total_tokens
                    }
                });
                apply_scripted_cache_usage(
                    &mut completed_response["usage"],
                    usage,
                    UsageWire::OpenAi,
                );
                let completed_event = serde_json::json!({
                    "type": "response.completed",
                    "response": completed_response.clone()
                });
                push_event(&mut sse_events, "response.completed", completed_event);
                sse_events.push("data: [DONE]\n\n".to_string());
            }
        }

        // Combine all SSE events into a single response
        let sse_data = sse_events.join("");

        Ok(ProxyResponse {
            status: 200,
            payload: serde_json::Value::Null,
            headers: std::collections::HashMap::from([
                ("content-type".to_string(), "text/event-stream".to_string()),
                ("cache-control".to_string(), "no-cache".to_string()),
            ]),
            sse_data: Some(sse_data),
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        })
    }

    /// Helper function to chunk text into realistic pieces for streaming based on API style
    fn chunk_text(&self, text: &str, client_format: crate::converters::ApiFormat) -> Vec<String> {
        // Different chunking strategies based on API provider behavior
        let (min_chunk_size, max_chunk_size) = match client_format {
            // Anthropic tends to emit larger chunks (5-15 characters)
            crate::converters::ApiFormat::Anthropic => (5, 15),
            // OpenAI emits smaller chunks (1-3 characters)
            crate::converters::ApiFormat::OpenAI
            | crate::converters::ApiFormat::OpenAIResponses => (1, 3),
        };

        let mut chunks = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;

        while i < chars.len() {
            // Vary chunk size slightly for realism
            let chunk_size = if chars.len() - i <= min_chunk_size {
                chars.len() - i // Last chunk gets remaining characters
            } else {
                let variation = i % 3; // Simple pseudo-random variation
                (min_chunk_size + variation).min(max_chunk_size).min(chars.len() - i)
            };

            let chunk: String = chars[i..i + chunk_size].iter().collect();
            chunks.push(chunk);
            i += chunk_size;
        }

        chunks
    }
}

fn env_flag(name: &str, default: bool) -> bool {
    std::env::var(name)
        .map(|value| match value.to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        })
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_scenario_format::{Scenario, TaggedTimelineEvent, TimelineEvent};
    use std::io::Write;
    use std::time::SystemTime;

    /// The `claude-code-default` pin from `nix/agent-versions.nix` — the Claude
    /// build the native-TUI question tests actually spawn and thread to the
    /// proxy as `--agent-version`.
    ///
    /// Read from the pin file rather than hardcoded so these tests keep
    /// following the rolling window. A frozen literal is exactly how the
    /// capability registry rotted: the version on PATH left the enumerated set
    /// and every scripted question for it was silently dropped.
    fn claude_code_default_pin() -> String {
        let pins =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nix/agent-versions.nix");
        let text = std::fs::read_to_string(&pins)
            .unwrap_or_else(|e| panic!("read {}: {e}", pins.display()));
        text.lines()
            .find_map(|line| {
                let (name, value) = line.trim().split_once('=')?;
                (name.trim() == "claude-code-default").then(|| {
                    value.trim().trim_end_matches(';').trim().trim_matches('"').to_string()
                })
            })
            .filter(|pin| !pin.is_empty())
            .unwrap_or_else(|| panic!("no claude-code-default pin in {}", pins.display()))
    }

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("llm_api_proxy_scenario_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let mut file = std::fs::File::create(&dir).expect("create log file");
            writeln!(file, "test={test_name}\nlog={}", dir.display()).expect("initialize test log");
            file.flush().expect("flush initialized test log");
            Self { file, path: dir }
        }

        fn record(&mut self, label: &str, value: &impl std::fmt::Debug) {
            writeln!(self.file, "{label}: {value:#?}").expect("write scenario test log");
            self.file.flush().expect("flush scenario test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    const MULTI_ROLE_SCENARIO: &str = r#"
name: multi_role_test
timeline:
  - role: implementation
    userInputs:
      - relativeTime: 0
        input: "implement the feature"
  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 100
            content: "I will implement the feature now."
  - role: manager
    userInputs:
      - relativeTime: 0
        input: "review the code"
  - role: manager
    llmResponse:
      - assistant:
          - relativeTime: 100
            content: "The code looks good, approving."
  - userInputs:
      - relativeTime: 0
        input: "shared prompt"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Shared response visible to all."
"#;

    fn make_session(role: Option<&str>) -> ScenarioSession {
        let tp = Arc::new(tool_profiles::ToolProfiles::new());
        let mut s = ScenarioSession::new(
            "test-session".to_string(),
            tp,
            tool_profiles::AgentSoftware::Claude,
            "unknown".to_string(),
            None,
        );
        s.role = role.map(|r| r.to_string());
        s.scenario_started = true;
        s
    }

    fn parse_scenario(yaml: &str) -> Scenario {
        serde_yaml::from_str(yaml).expect("parse scenario YAML")
    }

    #[test]
    fn anthropic_user_tool_result_is_next_response_with_tool_use_id() {
        let session = make_session(Some("main_agent"));
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": "claude-task-tests",
                            "name": "Task",
                            "input": {"prompt": "Create comprehensive unit tests"}
                        }]
                    },
                    {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "claude-task-tests",
                            "content": [
                                {"type": "text", "text": "Sub-agent finished"},
                                {"type": "text", "text": "agentId: child"}
                            ]
                        }]
                    },
                    {
                        "role": "system",
                        "content": "Available agent types and skills for this turn"
                    }
                ]
            }),
            headers: Default::default(),
            request_id: "anthropic-tool-result".to_string(),
            streaming: true,
        };

        assert!(matches!(
            session.analyze_agent_expectation(&request).expect("expectation should parse"),
            AgentExpectation::NextResponse
        ));
        assert_eq!(
            session
                .extract_last_tool_call_id(&request)
                .expect("tool call id should parse")
                .as_deref(),
            Some("claude-task-tests")
        );
        assert_eq!(
            session.extract_last_tool_content(&request).expect("tool content should parse"),
            serde_json::json!([
                {"type": "text", "text": "Sub-agent finished"},
                {"type": "text", "text": "agentId: child"}
            ])
        );
    }

    const CLAUDE_MULTI_BLOCK_PROMPT: &str = "Create a utils module for the project. Read the existing config, search for related patterns, then create and refine the module. Delegate test file creation to a sub-agent.";

    fn claude_multi_block_user_request(streaming: bool) -> ProxyRequest {
        ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {
                                "type": "text",
                                "text": "<system-reminder>\nUse the available skills when appropriate.\n</system-reminder>"
                            },
                            {
                                "type": "text",
                                "text": "<system-reminder>\ncurrentDate: 2026-05-05\n</system-reminder>"
                            },
                            {
                                "type": "text",
                                "text": CLAUDE_MULTI_BLOCK_PROMPT,
                                "cache_control": {"type": "ephemeral"}
                            }
                        ]
                    },
                    {
                        "role": "system",
                        "content": "Available agent types and skills for this turn"
                    }
                ],
                "stream": streaming
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-claude-multi-block-user-request".to_string(),
            streaming,
        }
    }

    fn make_opencode_session() -> ScenarioSession {
        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Opencode;
        session
    }

    fn openai_chat_user_request(content: &str, streaming: bool) -> ProxyRequest {
        ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": content}
                ],
                "stream": streaming
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-openai-chat-user".to_string(),
            streaming,
        }
    }

    fn openai_responses_user_request(content: &str, streaming: bool) -> ProxyRequest {
        ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": content
                    }]
                }],
                "stream": streaming
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-openai-responses-user".to_string(),
            streaming,
        }
    }

    fn grok_session_title_responses_request(user_query: &str, streaming: bool) -> ProxyRequest {
        ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "grok-build",
                "input": [
                    {
                        "type": "message",
                        "role": "system",
                        "content": "You are tasked with generating the session title. Just generate the session_title and nothing else"
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": format!("<user_query>\n{user_query}\n</user_query>")
                    }
                ],
                "tool_choice": {
                    "type": "function",
                    "name": "session_title"
                },
                "tools": [{
                    "type": "function",
                    "name": "session_title",
                    "description": "Generate the session_title which we use for the user_message",
                    "parameters": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "session_title": {
                                "type": "string",
                                "description": "Final session title, just 5-10 word descriptive title for the session."
                            }
                        },
                        "required": ["session_title"]
                    }
                }],
                "stream": streaming
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-grok-session-title-responses".to_string(),
            streaming,
        }
    }

    fn opencode_responses_user_request_without_message_type(
        content: &str,
        streaming: bool,
    ) -> ProxyRequest {
        ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {
                        "role": "system",
                        "content": [{
                            "type": "input_text",
                            "text": "You are OpenCode running in a test workspace."
                        }]
                    },
                    {
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": content
                        }]
                    }
                ],
                "stream": streaming
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-opencode-responses-user-without-message-type".to_string(),
            streaming,
        }
    }

    fn collect_openai_chat_sse_text(sse: &str) -> String {
        let mut text = String::new();
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let chunk: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            for choice in chunk["choices"].as_array().expect("choices array") {
                if let Some(delta) = choice["delta"]["content"].as_str() {
                    text.push_str(delta);
                }
            }
        }
        text
    }

    fn collect_openai_responses_sse_text(sse: &str) -> String {
        let mut text = String::new();
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let event: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            if event.get("type").and_then(|value| value.as_str())
                == Some("response.output_text.delta")
            {
                text.push_str(
                    event
                        .get("delta")
                        .and_then(|value| value.as_str())
                        .expect("text delta should be a string"),
                );
            }
        }
        text
    }

    fn collect_openai_responses_sse_events(sse: &str) -> Vec<serde_json::Value> {
        sse.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|line| *line != "[DONE]")
            .map(|line| serde_json::from_str(line).expect("SSE data line should be JSON"))
            .collect()
    }

    fn assert_openai_responses_sse_done_marker(sse: &str) {
        assert!(
            sse.lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .any(|line| line == "[DONE]"),
            "Responses SSE stream should terminate with data: [DONE]"
        );
    }

    fn assert_openai_responses_sse_sequence_numbers(events: &[serde_json::Value]) {
        assert!(
            !events.is_empty(),
            "Responses SSE stream should not be empty"
        );
        for (expected_sequence, event) in events.iter().enumerate() {
            assert_eq!(
                event.get("sequence_number").and_then(|value| value.as_u64()),
                Some(expected_sequence as u64),
                "Responses SSE event must include contiguous sequence_number: {event:#?}"
            );
        }
    }

    fn assert_openai_responses_sse_grok_required_fields(events: &[serde_json::Value]) {
        for event in events {
            match event.get("type").and_then(|value| value.as_str()) {
                Some("response.content_part.added" | "response.content_part.done") => {
                    let part = event.get("part").expect("content_part event should include part");
                    if part.get("type").and_then(|value| value.as_str()) == Some("output_text") {
                        assert!(
                            part.get("annotations").and_then(|value| value.as_array()).is_some(),
                            "Grok requires output_text content parts to include annotations: {event:#?}"
                        );
                    }
                }
                Some("response.output_item.done") => {
                    if event["item"]["type"].as_str() == Some("function_call") {
                        assert!(
                            event["item"]["id"].as_str().is_some_and(|id| id.starts_with("fc_")),
                            "Grok requires function call output item ids to use the item namespace: {event:#?}"
                        );
                        let call_id =
                            event["item"].get("call_id").and_then(|value| value.as_str()).expect(
                                "Grok requires completed function call items to preserve call_id",
                            );
                        assert_ne!(
                            event["item"].get("id").and_then(|value| value.as_str()),
                            Some(call_id),
                            "Grok requires function call item id to stay distinct from call_id: {event:#?}"
                        );
                    }
                    if let Some(content) = event["item"]["content"].as_array() {
                        for part in content {
                            if part.get("type").and_then(|value| value.as_str())
                                == Some("output_text")
                            {
                                assert!(
                                    part.get("annotations")
                                        .and_then(|value| value.as_array())
                                        .is_some(),
                                    "Grok requires completed output_text items to include annotations: {event:#?}"
                                );
                            }
                        }
                    }
                }
                Some("response.done") => {
                    panic!("Grok rejects unsupported response.done streaming events: {event:#?}");
                }
                Some("response.created" | "response.in_progress" | "response.completed") => {
                    let response = event
                        .get("response")
                        .expect("response lifecycle event should include response");
                    assert!(
                        response.get("created_at").and_then(|value| value.as_i64()).is_some(),
                        "Grok requires lifecycle response.created_at: {event:#?}"
                    );
                    assert_eq!(
                        response.get("object").and_then(|value| value.as_str()),
                        Some("response"),
                        "Grok requires lifecycle response.object: {event:#?}"
                    );
                    assert!(
                        response.get("output").and_then(|value| value.as_array()).is_some(),
                        "Grok requires lifecycle response.output: {event:#?}"
                    );
                }
                Some(
                    "response.function_call_arguments.delta"
                    | "response.function_call_arguments.done",
                ) => {
                    assert!(
                        event
                            .get("item_id")
                            .and_then(|value| value.as_str())
                            .is_some_and(|id| id.starts_with("fc_")),
                        "Grok requires function call argument events to carry the stable item id: {event:#?}"
                    );
                    assert!(
                        event.get("call_id").and_then(|value| value.as_str()).is_some(),
                        "Grok requires function call argument events to preserve call_id: {event:#?}"
                    );
                    assert!(
                        event.get("output_index").and_then(|value| value.as_u64()).is_some(),
                        "Grok requires function call argument events to carry output_index: {event:#?}"
                    );
                }
                _ => {}
            }
        }
    }

    fn collect_anthropic_sse_text(sse: &str) -> String {
        let mut text = String::new();
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            let event: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            if event.get("type").and_then(|value| value.as_str()) == Some("content_block_delta") {
                if let Some(delta) = event["delta"]["text"].as_str() {
                    text.push_str(delta);
                }
            }
        }
        text
    }

    fn anthropic_stream_stop_reason(sse_data: &str) -> Option<String> {
        for line in sse_data.lines().filter_map(|line| line.strip_prefix("data: ")) {
            let event: serde_json::Value = serde_json::from_str(line).ok()?;
            if event.get("type").and_then(|value| value.as_str()) == Some("message_delta") {
                return event["delta"]["stop_reason"].as_str().map(ToString::to_string);
            }
        }
        None
    }

    #[test]
    fn prompt_candidates_include_later_claude_user_text_block() {
        let request = claude_multi_block_user_request(true);
        let candidates = extract_prompt_candidates_from_request(&request);

        assert!(
            candidates.iter().any(|candidate| candidate == CLAUDE_MULTI_BLOCK_PROMPT),
            "prompt candidates should include the actual user prompt block: {candidates:#?}"
        );
        assert!(
            candidates.iter().any(|candidate| candidate.contains("currentDate")
                && candidate.contains(CLAUDE_MULTI_BLOCK_PROMPT)),
            "prompt candidates should retain a full joined view for role/content matching: {candidates:#?}"
        );
    }

    #[test]
    fn prompt_candidates_include_responses_user_item_without_message_type() {
        let request = opencode_responses_user_request_without_message_type(
            "Create a file named test.txt with content hello",
            true,
        );
        let candidates = extract_prompt_candidates_from_request(&request);

        assert!(
            candidates
                .iter()
                .any(|candidate| candidate == "Create a file named test.txt with content hello"),
            "Responses prompt candidates should treat role-bearing input items without type as messages: {candidates:#?}"
        );
    }

    #[test]
    fn scenario_matching_uses_later_claude_user_text_block_for_terminal_gates() {
        let mut log =
            TestLog::new("scenario_matching_uses_later_claude_user_text_block_for_terminal_gates");
        let mut player = make_player();
        let wrong = parse_scenario(
            r#"
name: wrong_prompt
initialPrompt: "Summarize the architecture"
server:
  roles:
    wrong_child:
      parentWaitsForTerminalAfterTool: spawn-wrong
      parentRole: main_agent
timeline: []
"#,
        );
        let matching = parse_scenario(
            r#"
name: claude_multi_block_prompt
initialPrompt: "Create a utils module for the project. Read the existing config, search for related patterns, then create and refine the module. Delegate test file creation to a sub-agent."
server:
  roles:
    matched_child:
      parentWaitsForTerminalAfterTool: spawn-matched
      parentRole: main_agent
timeline: []
"#,
        );
        player.scenarios = vec![
            ScenarioRecord {
                scenario: wrong,
                path: std::path::PathBuf::from("wrong.yaml"),
            },
            ScenarioRecord {
                scenario: matching,
                path: std::path::PathBuf::from("matching.yaml"),
            },
        ];

        let mut request = claude_multi_block_user_request(true);
        request.headers.insert("x-ah-e2e-role".to_string(), "main_agent".to_string());
        request
            .payload
            .get_mut("messages")
            .and_then(JsonValue::as_array_mut)
            .expect("Claude request must contain message history")
            .push(serde_json::json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "spawn-matched",
                    "content": "matched child completed"
                }]
            }));
        let matched = player
            .find_scenario_for_request(&request)
            .expect("scenario should be selected from a later content block");
        let handle = player
            .parent_wait_for_child_terminal_handle(&request)
            .expect("terminal gate lookup must use the same matched scenario as playback");
        log.record("request", &request);
        log.record("matched scenario", &matched.name);
        log.record("terminal gate", &handle);

        assert_eq!(matched.name, "claude_multi_block_prompt");
        assert_eq!(handle.role_name, "matched_child");
        assert_eq!(handle.trigger_tool_use_id, "spawn-matched");
    }

    #[test]
    fn anthropic_claude_multi_block_user_content_matches_tool_turn() {
        let scenario = parse_scenario(
            r#"
name: claude_multi_block_tool_turn
timeline:
  - userInputs:
      - relativeTime: 0
        input: >
          Create a utils module for the project. Read the existing config,
          search for related patterns, then create and refine the module.
          Delegate test file creation to a sub-agent.
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll inspect the project before editing."
  - agentToolUse:
      toolName: runCmd
      toolCallId: toolu_read_config
      args:
        command: "cat src/config.rs"
        description: "Read the existing config"
      result: "pub struct Config;"
      status: ok
"#,
        );
        let mut session = make_session(None);
        let request = claude_multi_block_user_request(true);

        assert_eq!(
            session
                .analyze_agent_expectation(&request)
                .expect("trailing system metadata must not mask the user prompt"),
            AgentExpectation::AssistantResponse
        );

        let response = session
            .find_response_for_user_input(
                &scenario,
                &request,
                crate::converters::ApiFormat::Anthropic,
                true,
            )
            .expect("multi-block Claude prompt should drive the scenario tool turn");
        let sse = response.sse_data.expect("streaming Anthropic response should include SSE data");
        let text = collect_anthropic_sse_text(&sse);

        assert!(
            text.contains("I'll inspect the project before editing."),
            "assistant text should be preserved in the tool turn SSE: {sse}"
        );
        assert!(
            sse.contains(r#""type":"tool_use""#),
            "matched turn should produce an Anthropic tool_use block: {sse}"
        );
        assert_eq!(
            anthropic_stream_stop_reason(&sse).as_deref(),
            Some("tool_use")
        );
    }

    /// A value the CALLER chose is lifted out of the live prompt.
    ///
    /// An orchestration loop tells the agent where to write its report, at a
    /// per-round path inside a temporary workspace. No scenario can spell that
    /// out ahead of time, so without this the step is only scriptable by
    /// mocking the agent instead of the provider.
    #[test]
    fn a_prompt_between_placeholder_is_read_off_the_live_prompt() {
        let request = claude_multi_block_user_request(false);
        // The fixture's own user text is the anchor for this capture.
        let resolved = resolve_prompt_between(
            "reports/${prompt_between:Create a | module}.json",
            Some(&request),
        )
        .expect("capture should resolve from the request's own prompt");
        assert_eq!(resolved, "reports/utils.json");
    }

    /// A capture can be read off a `role: "system"` entry of `messages`, and
    /// only after every earlier haystack missed it.
    ///
    /// Claude Code sends its environment section — the session's working
    /// directory — as such an entry. A session running in a worktree the daemon
    /// provisioned after the mock started writes there, and a scenario anchors
    /// its paths on that line to follow it.
    #[test]
    fn a_prompt_between_placeholder_reads_a_system_role_message_last() {
        let mut request = claude_multi_block_user_request(false);
        request.payload["messages"].as_array_mut().unwrap().push(serde_json::json!({
            "role": "system",
            "content": [{ "type": "text", "text": "# Environment\n - Primary working directory: /tmp/wt-7\n - Is a git repository: true" }]
        }));
        let resolved = resolve_prompt_between(
            "${prompt_between:Primary working directory: |\n}/notes.md",
            Some(&request),
        )
        .expect("the working directory is read off the system-role message");
        assert_eq!(resolved, "/tmp/wt-7/notes.md");
        // A user-prompt capture still resolves from the user prompt, unchanged.
        assert_eq!(
            resolve_prompt_between("${prompt_between:Create a | module}", Some(&request)).unwrap(),
            "utils"
        );
    }

    /// A capture the prompt does not satisfy FAILS rather than writing
    /// somewhere else.
    ///
    /// The alternative is an artifact written where the caller is not looking,
    /// and a caller that then reports a missing file with no explanation.
    #[test]
    fn a_prompt_between_placeholder_the_prompt_cannot_satisfy_is_an_error() {
        let request = claude_multi_block_user_request(false);
        let err = resolve_prompt_between("${prompt_between:NO SUCH ANCHOR|xx}", Some(&request))
            .expect_err("an unsatisfiable capture must not silently resolve");
        assert!(
            format!("{err}").contains("NO SUCH ANCHOR"),
            "the failure must name what it could not find: {err}"
        );
    }

    /// A malformed placeholder says what is wrong with it.
    #[test]
    fn a_prompt_between_placeholder_needs_two_literals() {
        let err = resolve_prompt_between("${prompt_between:only-one}", None)
            .expect_err("a one-literal capture is malformed");
        assert!(format!("{err}").contains('|'), "{err}");
    }

    /// Text with no placeholder is returned untouched.
    #[test]
    fn text_without_a_placeholder_is_left_alone() {
        assert_eq!(
            resolve_prompt_between("plain/path.json", None).unwrap(),
            "plain/path.json"
        );
    }

    #[test]
    fn slice_between_takes_the_first_occurrence() {
        assert_eq!(
            slice_between("Write `a/b.json`: now", "Write `", "`").as_deref(),
            Some("a/b.json")
        );
        assert_eq!(slice_between("nothing here", "Write `", "`"), None);
    }

    #[test]
    fn workspace_root_from_scenario_defines_prefers_explicit_root() {
        let defines = vec![
            "cwd=/tmp/cwd".to_string(),
            "workspace_root=/tmp/workspace-root".to_string(),
        ];

        assert_eq!(
            ScenarioPlayer::workspace_root_from_scenario_defines(Some(&defines)),
            Some(PathBuf::from("/tmp/workspace-root"))
        );
    }

    #[test]
    fn workspace_root_from_scenario_defines_accepts_cwd_fallback() {
        let defines = vec!["cwd=/tmp/cwd".to_string()];

        assert_eq!(
            ScenarioPlayer::workspace_root_from_scenario_defines(Some(&defines)),
            Some(PathBuf::from("/tmp/cwd"))
        );
    }

    #[test]
    fn event_visible_no_role_tag_visible_to_all() {
        let session = make_session(Some("implementation"));
        let tagged = TaggedTimelineEvent::from(TimelineEvent::Complete { complete: true });
        assert!(session.event_visible(&tagged));
    }

    #[test]
    fn event_visible_matching_role() {
        let session = make_session(Some("manager"));
        let tagged = TaggedTimelineEvent {
            role: Some("manager".to_string()),
            event: TimelineEvent::Complete { complete: true },
        };
        assert!(session.event_visible(&tagged));
    }

    #[test]
    fn event_visible_mismatched_role() {
        let session = make_session(Some("implementation"));
        let tagged = TaggedTimelineEvent {
            role: Some("manager".to_string()),
            event: TimelineEvent::Complete { complete: true },
        };
        assert!(!session.event_visible(&tagged));
    }

    #[test]
    fn event_visible_session_without_role_skips_tagged() {
        let session = make_session(None);
        let tagged = TaggedTimelineEvent {
            role: Some("manager".to_string()),
            event: TimelineEvent::Complete { complete: true },
        };
        assert!(!session.event_visible(&tagged));
    }

    #[test]
    fn multi_role_sequential_response_implementation() {
        let scenario = parse_scenario(MULTI_ROLE_SCENARIO);
        let mut session = make_session(Some("implementation"));

        // Sequential advance should find only the implementation llmResponse
        let response = session
            .find_next_sequential_response(
                &scenario,
                None,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("should find implementation response");

        // Verify we got a response (status 200)
        assert_eq!(response.status, 200);

        // The response payload should contain the implementation text
        let payload_str = serde_json::to_string(&response.payload).unwrap();
        assert!(
            payload_str.contains("I will implement the feature now"),
            "Expected implementation response text, got: {}",
            payload_str
        );
    }

    #[test]
    fn multi_role_sequential_response_manager() {
        let scenario = parse_scenario(MULTI_ROLE_SCENARIO);
        let mut session = make_session(Some("manager"));

        // Sequential advance should find only the manager llmResponse
        let response = session
            .find_next_sequential_response(
                &scenario,
                None,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("should find manager response");

        assert_eq!(response.status, 200);

        let payload_str = serde_json::to_string(&response.payload).unwrap();
        assert!(
            payload_str.contains("The code looks good"),
            "Expected manager response text, got: {}",
            payload_str
        );
    }

    #[test]
    fn multi_role_independent_cursor_advancement() {
        let scenario = parse_scenario(MULTI_ROLE_SCENARIO);
        let mut impl_session = make_session(Some("implementation"));
        let mut mgr_session = make_session(Some("manager"));

        // Advance implementation session
        let _impl_resp = impl_session
            .find_next_sequential_response(
                &scenario,
                None,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("implementation response");

        // Implementation cursor advanced past its events
        let impl_cursor = impl_session.current_event_index;
        assert!(
            impl_cursor > 0,
            "implementation cursor should have advanced"
        );

        // Manager cursor is still at 0 — independent session
        assert_eq!(mgr_session.current_event_index, 0);

        // Now advance manager session
        let mgr_resp = mgr_session
            .find_next_sequential_response(
                &scenario,
                None,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("manager response");

        let mgr_payload = serde_json::to_string(&mgr_resp.payload).unwrap();
        assert!(
            mgr_payload.contains("The code looks good"),
            "Manager should get its own response, got: {}",
            mgr_payload
        );
    }

    #[test]
    fn multi_role_content_based_matching() {
        let scenario = parse_scenario(MULTI_ROLE_SCENARIO);
        let mut impl_session = make_session(Some("implementation"));

        // Build a request with user content that matches the implementation userInput
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "implement the feature"}
                ]
            }),
            headers: {
                let mut h = std::collections::HashMap::new();
                h.insert("x-ah-e2e-role".to_string(), "implementation".to_string());
                h
            },
            request_id: "test-req-1".to_string(),
            streaming: false,
        };

        let response = impl_session
            .find_response_for_user_input(
                &scenario,
                &request,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("should find implementation response by content match");

        assert_eq!(response.status, 200);
        let payload_str = serde_json::to_string(&response.payload).unwrap();
        assert!(
            payload_str.contains("I will implement the feature now"),
            "Expected implementation response, got: {}",
            payload_str
        );
    }

    #[test]
    fn role_header_not_matching_other_roles_content() {
        let scenario = parse_scenario(MULTI_ROLE_SCENARIO);
        let mut impl_session = make_session(Some("implementation"));

        // Build a request with content that matches manager's userInput
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "review the code"}
                ]
            }),
            headers: {
                let mut h = std::collections::HashMap::new();
                h.insert("x-ah-e2e-role".to_string(), "implementation".to_string());
                h
            },
            request_id: "test-req-2".to_string(),
            streaming: false,
        };

        // Implementation session should NOT find the manager's userInput
        let result = impl_session.find_response_for_user_input(
            &scenario,
            &request,
            crate::converters::ApiFormat::Anthropic,
            false,
        );
        assert!(
            result.is_err(),
            "Implementation session should not match manager's userInput"
        );
    }

    #[test]
    fn incomplete_shell_tool_result_does_not_advance_by_tool_call_id() {
        let scenario = parse_scenario(
            r#"
name: incomplete_tool_result
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a file named test.txt with content hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll create the file for you."
  - agentToolUse:
      toolName: writeFile
      toolCallId: copilot-write-test
      args:
        path: "test.txt"
        text: "hello"
      result: "Created test.txt"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Done. Created test.txt with content hello."
"#,
        );
        let mut session = make_session(None);
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": "I'll create the file for you.",
                        "tool_calls": [
                            {
                                "id": "copilot-write-test",
                                "type": "function",
                                "function": {
                                    "name": "bash",
                                    "arguments": "{}"
                                }
                            }
                        ]
                    },
                    {
                        "role": "tool",
                        "tool_call_id": "copilot-write-test",
                        "content": "<command with shellId: 0 is still running after 30 seconds. The command is still running but hasn't produced output yet. It may be waiting for input or still processing. Use read_bash to continue waiting, write_bash if you think it needs input, or stop_bash to stop it.>"
                    }
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-incomplete-tool-result".to_string(),
            streaming: false,
        };

        let result = session.find_next_scenario_event(
            &scenario,
            AgentExpectation::NextResponse,
            &request,
            crate::converters::ApiFormat::OpenAI,
            false,
        );

        let err = result.expect_err("incomplete shell result must not advance playback");
        assert!(
            err.to_string().contains("still running"),
            "unexpected error: {err}"
        );
        assert_eq!(
            session.current_event_index, 0,
            "scenario cursor must not advance after an incomplete tool result"
        );
    }

    #[test]
    fn failed_tool_result_does_not_advance_success_tool_by_tool_call_id() {
        let scenario = parse_scenario(
            r#"
name: failed_tool_result
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a file named test.txt with content hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll create the file for you."
  - agentToolUse:
      toolName: writeFile
      toolCallId: copilot-write-test
      args:
        path: "test.txt"
        text: "hello"
      result: "Created test.txt"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Done. Created test.txt with content hello."
"#,
        );
        let mut session = make_session(None);
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": "I'll create the file for you.",
                        "tool_calls": [
                            {
                                "id": "copilot-write-test",
                                "type": "function",
                                "function": {
                                    "name": "create",
                                    "arguments": "{}"
                                }
                            }
                        ]
                    },
                    {
                        "role": "tool",
                        "tool_call_id": "copilot-write-test",
                        "content": "Path \"test.txt\" is not absolute. Please provide an absolute path."
                    }
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-failed-tool-result".to_string(),
            streaming: false,
        };

        let result = session.find_next_scenario_event(
            &scenario,
            AgentExpectation::NextResponse,
            &request,
            crate::converters::ApiFormat::OpenAI,
            false,
        );

        let err = result.expect_err("failed tool result must not advance playback");
        assert!(
            err.to_string().contains("failure/error"),
            "unexpected error: {err}"
        );
        assert_eq!(
            session.current_event_index, 0,
            "scenario cursor must not advance after a failed tool result"
        );
    }

    #[test]
    fn tool_result_failure_detection_covers_structured_results() {
        for value in [
            serde_json::json!("Error: permission denied"),
            serde_json::json!({"is_error": true, "content": "permission denied"}),
            serde_json::json!({"success": false, "output": "command failed"}),
            serde_json::json!({"status": "failed"}),
            serde_json::json!({"exit_code": 2}),
            serde_json::json!([{"text": "Path \"test.txt\" is not absolute. Please provide an absolute path."}]),
        ] {
            assert!(
                ScenarioSession::tool_result_indicates_failed_execution(&value),
                "{value}"
            );
        }

        for value in [
            serde_json::json!("Created test.txt"),
            serde_json::json!({"success": true, "output": "ok"}),
            serde_json::json!({"status": "ok"}),
            serde_json::json!({"error": null}),
            serde_json::json!({"exit_code": 0}),
        ] {
            assert!(
                !ScenarioSession::tool_result_indicates_failed_execution(&value),
                "{value}"
            );
        }
    }

    /// Codex's `exec_command` tool wraps the underlying command output with
    /// structured metadata that always includes a "Process exited with code N"
    /// line. When N == 0 the command succeeded — even if its captured output
    /// contains incidental substrings the failure heuristic would otherwise
    /// flag, such as cargo's benign `warning: failed to save last-use data`
    /// or transient `error: ...` lines on stderr. Without this carve-out the
    /// scenario engine refuses to advance playback after an exec_command
    /// completion and the agent (which has no scripted error path) exits
    /// mid-scenario.
    #[test]
    fn explicit_process_exit_code_zero_overrides_failure_heuristics() {
        let cases = [
            // Codex's exec_command output prefix for a successful clippy run
            // that emitted a "warning: failed to ..." line on stdout.
            "Command: /run/current-system/sw/bin/zsh -lc 'cargo clippy -- -D warnings'\nChunk ID: eaf8ca\nWall time: 0.28 seconds\nProcess exited with code 0\nOriginal token count: 1155\nOutput:\n    Updating crates.io index\nwarning: failed to save last-use data\n    Compiling data-pipeline v0.2.0\n    Finished `dev` profile [unoptimized + debuginfo]",
            // Other common wrappers that explicitly tag success.
            "Output of `pytest`:\n...\nexit code: 0\n",
            "exit status 0\nbuild succeeded",
        ];
        for value in cases {
            let json = serde_json::Value::String(value.to_string());
            assert!(
                !ScenarioSession::tool_result_indicates_failed_execution(&json),
                "false-positive failure detection on success output: {value:?}"
            );
        }

        // Non-zero exit codes must NOT match the success carve-out — the
        // heuristic should still get a chance to flag a real failure. The
        // strings below combine a non-zero exit line with a substring that
        // the existing heuristic detects (e.g. `permission denied`).
        for value in [
            "Process exited with code 2\nError: permission denied while writing target",
            "exit code: 1\nfatal: tool execution failed: build aborted",
        ] {
            let json = serde_json::Value::String(value.to_string());
            assert!(
                ScenarioSession::tool_result_indicates_failed_execution(&json),
                "missed real failure: {value:?}"
            );
        }
    }

    /// When the scenario interleaves `llmResponse` (text) entries between
    /// consecutive `agentToolUse` entries, the engine must bundle the text
    /// with the next tool call into a single response. OpenAI Responses
    /// clients in non-interactive mode (notably `codex exec`) terminate the
    /// conversation as soon as they see an assistant turn without any
    /// `function_call` items, so the previous behaviour — emitting the
    /// intervening text on its own — caused the agent to stop mid-playback.
    /// See `find_response_for_tool_result` /
    /// `next_model_response_after_index` / `maybe_bundle_to_next_tool_use`.
    #[test]
    fn tool_result_response_bundles_text_with_following_tool_use() {
        let scenario = parse_scenario(
            r#"
name: tool_result_bundling
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Walk the data pipeline"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Reading the config first."
  - agentToolUse:
      toolName: readFile
      toolCallId: codex-read-config
      args:
        path: "Cargo.toml"
      result: "[package]\nname = \"data-pipeline\""
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Now I will write the validation module."
  - agentToolUse:
      toolName: writeFile
      toolCallId: codex-write-validate
      args:
        path: "src/validate.rs"
        text: "pub fn validate() {}"
      result: "File written: src/validate.rs"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "All done."
"#,
        );

        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Codex;
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-read-config",
                    "output": "[package]\nname = \"data-pipeline\""
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-bundle-tool-result".to_string(),
            streaming: false,
        };

        // Pretend the first tool call has already been emitted so the cursor
        // sits at the LlmResponse following codex-read-config.
        session.scenario_started = true;
        session.current_event_index = 3;

        let response = session
            .find_response_for_tool_result(
                &scenario,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("tool result should produce a bundled response");
        let serialized = serde_json::to_string(&response.payload).expect("serialize");
        assert!(
            serialized.contains("codex-write-validate"),
            "bundled response should include the next agentToolUse (codex-write-validate): {serialized}"
        );
        assert!(
            serialized.contains("Now I will write the validation module."),
            "bundled response should include the intervening llmResponse text: {serialized}"
        );
    }

    #[test]
    fn conditional_tool_round_boundary_preserves_agent_specific_bundling() {
        let mut log = TestLog::new("conditional_tool_round_boundary_preserves_bundling");
        let scenario = parse_scenario(
            r#"
name: read_before_overwrite_boundary
timeline:
  - agentToolUse:
      toolName: readFile
      toolCallId: read-existing-target
      args:
        path: "existing.txt"
      result: "old content"
      status: ok
  - llmResponse: []
    _meta:
      toolRoundBoundaryFor: [claude]
  - agentEdits:
      files:
        - path: "existing.txt"
          content: "new content"
          mode: create
"#,
        );
        ScenarioPlayer::validate_scenario(&scenario).expect("valid conditional boundary scenario");

        for (agent, expected_parts, expected_index) in [
            (tool_profiles::AgentSoftware::Claude, 1, 1),
            (tool_profiles::AgentSoftware::Codex, 2, 3),
            (tool_profiles::AgentSoftware::Goose, 2, 3),
        ] {
            let mut session = make_session(None);
            session.agent_type = agent;
            let mut parts = Vec::new();
            let next_index = session.collect_following_agent_actions(&scenario, 0, &mut parts);
            log.record("agent", &agent);
            log.record("response parts", &parts);
            log.record("next index", &next_index);

            assert_eq!(parts.len(), expected_parts, "unexpected bundle for {agent}");
            assert_eq!(next_index, expected_index, "unexpected cursor for {agent}");
            assert!(matches!(parts.first(), Some(ResponsePart::ToolUse(_))));
            assert_eq!(
                matches!(parts.get(1), Some(ResponsePart::FileEdit(_))),
                agent != tool_profiles::AgentSoftware::Claude,
                "only agents excluded from the boundary should bundle the overwrite"
            );
        }
    }

    #[test]
    fn unmarked_empty_response_remains_a_boundary_for_every_agent() {
        let mut log = TestLog::new("unmarked_empty_response_remains_global_boundary");
        let scenario = parse_scenario(
            r#"
name: intentional_empty_response
timeline:
  - agentToolUse:
      toolName: readFile
      toolCallId: first-read
      args:
        path: "first.txt"
      result: "first"
      status: ok
  - llmResponse: []
  - agentToolUse:
      toolName: readFile
      toolCallId: second-read
      args:
        path: "second.txt"
      result: "second"
      status: ok
"#,
        );

        for agent in [
            tool_profiles::AgentSoftware::Claude,
            tool_profiles::AgentSoftware::Codex,
            tool_profiles::AgentSoftware::Goose,
        ] {
            let mut session = make_session(None);
            session.agent_type = agent;
            let mut parts = Vec::new();
            let next_index = session.collect_following_agent_actions(&scenario, 0, &mut parts);
            log.record("agent", &agent);
            log.record("response parts", &parts);
            log.record("next index", &next_index);

            assert_eq!(
                parts.len(),
                1,
                "unmarked empty response changed for {agent}"
            );
            assert_eq!(
                next_index, 1,
                "unmarked empty response was skipped for {agent}"
            );
            assert!(matches!(parts.first(), Some(ResponsePart::ToolUse(_))));
        }
    }

    #[test]
    fn claude_boundary_advances_read_to_write_then_terminal_answer_once() {
        let mut log = TestLog::new("claude_boundary_cursor_round_trip");
        let scenario = parse_scenario(
            r#"
name: causal_boundary_cursor
timeline:
  - agentToolUse:
      toolName: readFile
      toolCallId: read-existing-target
      args:
        path: "existing.txt"
      result: "old content"
      status: ok
  - llmResponse: []
    _meta:
      toolRoundBoundaryFor: [claude]
  - agentEdits:
      files:
        - path: "existing.txt"
          content: "new content"
          mode: create
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Overwrite complete."
"#,
        );
        ScenarioPlayer::validate_scenario(&scenario).expect("valid conditional boundary scenario");

        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Claude;
        let mut first_parts = Vec::new();
        session.current_event_index =
            session.collect_following_agent_actions(&scenario, 0, &mut first_parts);
        assert_eq!(session.current_event_index, 1);
        assert_eq!(first_parts.len(), 1);

        let read_result = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": "read-existing-target",
                            "name": "Read",
                            "input": {"file_path": "existing.txt"}
                        }]
                    },
                    {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "read-existing-target",
                            "content": "old content"
                        }]
                    }
                ]
            }),
            headers: HashMap::new(),
            request_id: "claude-read-result".to_string(),
            streaming: false,
        };
        let write_response = session
            .find_response_for_tool_result(
                &scenario,
                &read_result,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("the successful Read result should release the Write");
        let write_payload =
            serde_json::to_string(&write_response.payload).expect("serialize Write response");
        log.record("write payload", &write_payload);
        log.record("cursor after write", &session.current_event_index);
        assert!(write_payload.contains("existing.txt"));
        assert!(write_payload.contains("new content"));
        assert!(write_payload.contains(r#""type":"tool_use""#));
        assert_eq!(
            session.current_event_index, 3,
            "the boundary and Write must each be consumed exactly once"
        );

        let terminal_response = session
            .find_next_sequential_response(
                &scenario,
                None,
                crate::converters::ApiFormat::Anthropic,
                false,
            )
            .expect("the terminal response should follow the Write");
        let terminal_payload =
            serde_json::to_string(&terminal_response.payload).expect("serialize terminal response");
        log.record("terminal payload", &terminal_payload);
        log.record("terminal cursor", &session.current_event_index);
        assert!(terminal_payload.contains("Overwrite complete."));
        assert!(!terminal_payload.contains(r#""type":"tool_use""#));
        assert_eq!(session.current_event_index, 4);
    }

    #[test]
    fn conditional_tool_round_boundary_rejects_non_causal_declarations() {
        let mut log = TestLog::new("conditional_tool_round_boundary_validation");
        for (label, yaml) in [
            (
                "unknown agent",
                r#"
name: invalid_agent_boundary
timeline:
  - agentToolUse:
      toolName: readFile
      args: {path: "target.txt"}
  - llmResponse: []
    _meta:
      toolRoundBoundaryFor: [unknown-agent]
  - agentEdits:
      files: [{path: "target.txt", content: "new", mode: create}]
"#,
            ),
            (
                "terminal boundary",
                r#"
name: terminal_boundary
timeline:
  - agentToolUse:
      toolName: readFile
      args: {path: "target.txt"}
  - llmResponse: []
    _meta:
      toolRoundBoundaryFor: [claude]
"#,
            ),
        ] {
            let scenario = parse_scenario(yaml);
            let error = ScenarioPlayer::validate_scenario(&scenario)
                .expect_err("invalid conditional boundary must fail scenario loading");
            log.record(label, &error.to_string());
            if label == "unknown agent" {
                let mut session = make_session(None);
                session.agent_type = tool_profiles::AgentSoftware::Codex;
                let mut parts = Vec::new();
                let next_index = session.collect_following_agent_actions(&scenario, 0, &mut parts);
                assert_eq!(
                    next_index, 1,
                    "malformed metadata must fail closed at runtime"
                );
                assert_eq!(parts.len(), 1);
            }
        }
    }

    #[test]
    fn codex_spawn_agent_placeholder_resolves_current_and_cached_outputs() {
        let scenario = parse_scenario(
            r#"
name: codex_wait_agent_resolution
timeline:
  - role: main_agent
    userInputs:
      - relativeTime: 0
        input: "Create validation tests"
  - role: main_agent
    agentToolUse:
      toolName: task
      toolCallId: codex-task-tests
      args:
        message: "Create unit tests"
        fork_context: true
  - role: sub_agent
    userInputs:
      - relativeTime: 0
        input: "Create unit tests"
  - role: sub_agent
    agentToolUse:
      toolName: runCmd
      toolCallId: codex-sub-run-tests
      args:
        cmd: "cargo test"
      result: "ok"
      status: ok
  - role: sub_agent
    complete: true
  - role: main_agent
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Waiting for the test sub-agent."
  - role: main_agent
    agentToolUse:
      toolName: wait_agent
      toolCallId: codex-wait-tests
      args:
        timeout_ms: 30000
  - role: main_agent
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Closing the test sub-agent."
  - role: main_agent
    agentToolUse:
      toolName: close_agent
      toolCallId: codex-close-tests
      args:
        target: '${spawn_agent_id:codex-task-tests}'
"#,
        );
        let mut session = make_session(Some("main_agent"));
        session.agent_type = tool_profiles::AgentSoftware::Codex;
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-task-tests",
                    "output": "{\"task_name\":\"/root/validation_tests\"}"
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-codex-wait-agent-resolution".to_string(),
            streaming: false,
        };

        let response = session
            .find_response_for_tool_result(
                &scenario,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("spawn result should produce a wait_agent call");

        let output = response.payload["output"].as_array().expect("Responses output");
        let wait_call = output
            .iter()
            .find(|item| {
                item.get("type").and_then(|value| value.as_str()) == Some("function_call")
                    && item.get("call_id").and_then(|value| value.as_str())
                        == Some("codex-wait-tests")
            })
            .unwrap_or_else(|| panic!("response must include codex-wait-tests: {output:#?}"));
        let arguments: JsonValue = serde_json::from_str(
            wait_call["arguments"]
                .as_str()
                .expect("function_call arguments should be a JSON string"),
        )
        .expect("function_call arguments should parse");
        assert!(
            arguments.get("targets").is_none(),
            "current wait_agent schema waits for any mailbox update: {arguments}"
        );
        assert_eq!(arguments["timeout_ms"], serde_json::json!(30000));

        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-wait-tests",
                    "output": "{\"status\":{\"/root/validation_tests\":{\"completed\":\"ok\"}},\"timed_out\":false}"
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-codex-close-agent-resolution".to_string(),
            streaming: false,
        };

        let response = session
            .find_response_for_tool_result(
                &scenario,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("wait result should produce a close_agent call");

        let output = response.payload["output"].as_array().expect("Responses output");
        let close_call = output
            .iter()
            .find(|item| {
                item.get("type").and_then(|value| value.as_str()) == Some("function_call")
                    && item.get("call_id").and_then(|value| value.as_str())
                        == Some("codex-close-tests")
            })
            .unwrap_or_else(|| panic!("response must include codex-close-tests: {output:#?}"));
        let arguments: JsonValue = serde_json::from_str(
            close_call["arguments"]
                .as_str()
                .expect("function_call arguments should be a JSON string"),
        )
        .expect("function_call arguments should parse");
        assert_eq!(
            arguments["target"],
            serde_json::json!("/root/validation_tests")
        );
        assert!(
            !close_call["arguments"]
                .as_str()
                .expect("function_call arguments should be a JSON string")
                .contains("${spawn_agent_id:"),
            "cached dynamic placeholder must not leak to Codex: {close_call:#?}"
        );
    }

    /// Approval-gate scenarios carry an `agentQuestion` record for Manager /
    /// human-answer bookkeeping, followed by the concrete
    /// `agentPermissionRequest` and the real tool execution. That confirmation
    /// is NOT a genuine agent question for Codex/OpenCode/ClaudeCode, so the
    /// proxy must not script it as Codex `request_user_input` or return an empty
    /// model turn. It should keep scanning and emit the following real tool call
    /// so the ACP client can surface `session/request_permission`.
    #[test]
    fn approval_gate_confirmation_skips_agent_question_and_emits_tool_use() {
        let scenario = parse_scenario(
            r#"
name: approval_gate_confirmation
timeline:
  - sessionStart:
      sessionId: "approval-gate"
  - userInputs:
      - relativeTime: 0
        input: "Delete the scratch file"
  - agentQuestion:
      answeredBy: human
      questions:
        - id: confirm_delete
          prompt: "Delete temp/scratch.tmp?"
          kind: confirmation
          expectedAnswer:
            confirm: true
  - agentPermissionRequest:
      title: "Delete File"
      message: "Delete temp/scratch.tmp?"
      options:
        - id: allow_once
          label: "Allow Once"
          kind: allow_once
        - id: reject_once
          label: "Deny"
          kind: reject_once
      decision:
        outcome: selected
        optionId: allow_once
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Confirmed. Deleting temp/scratch.tmp..."
  - agentToolUse:
      toolName: runCmd
      toolCallId: approval-delete-1
      args:
        command: "rm temp/scratch.tmp"
      result: "Deleted scratch.tmp"
      status: ok
"#,
        );

        assert!(
            question_tool_use_for(
                tool_profiles::AgentSoftware::Codex,
                None,
                ah_scenario_format::agent_question::AgentMode::Plan,
                ah_scenario_format::agent_question::QuestionTransport::Native,
                match &scenario.timeline[2].event {
                    TimelineEvent::AgentQuestion { agent_question, .. } => agent_question,
                    other => panic!("expected agentQuestion, got {other:?}"),
                },
            )
            .is_none(),
            "confirmation agentQuestion must not be scripted as Codex request_user_input"
        );

        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Codex;
        let response = session
            .next_model_response_after_index(
                &scenario,
                1,
                None,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("user prompt should produce the real delete tool call");
        let serialized = serde_json::to_string(&response.payload).expect("serialize");
        assert!(
            serialized.contains("approval-delete-1"),
            "approval-gate response should include the real tool call: {serialized}"
        );
        assert!(
            !serialized.contains("request_user_input"),
            "approval-gate confirmation must not become a genuine question tool: {serialized}"
        );
    }

    /// The bundling helper must NOT fire when the timeline genuinely ends
    /// with text content for the active role — that final llmResponse is the
    /// agent's terminal turn and we want the agent to stop. Equivalent to
    /// the macOS-observed behaviour where the conversation ends cleanly.
    #[test]
    fn final_text_only_response_is_not_bundled() {
        let scenario = parse_scenario(
            r#"
name: terminal_text_only
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Read the config"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Reading the config."
  - agentToolUse:
      toolName: readFile
      toolCallId: codex-read-config
      args:
        path: "Cargo.toml"
      result: "[package]\nname = \"data-pipeline\""
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "All done."
"#,
        );

        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Codex;
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-read-config",
                    "output": "[package]\nname = \"data-pipeline\""
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-terminal-text".to_string(),
            streaming: false,
        };

        session.scenario_started = true;
        session.current_event_index = 3;

        let response = session
            .find_response_for_tool_result(
                &scenario,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("terminal text-only response should still be emitted");
        let serialized = serde_json::to_string(&response.payload).expect("serialize");
        assert!(
            serialized.contains("All done."),
            "terminal response must carry the scripted text: {serialized}"
        );
        // No more tool calls exist after this point — the response must NOT
        // synthesise one.
        assert!(
            !serialized.contains("function_call"),
            "terminal text response must not include any function_call items: {serialized}"
        );
    }

    fn make_player() -> ScenarioPlayer {
        let config = Arc::new(RwLock::new(crate::config::ProxyConfig::default()));
        ScenarioPlayer {
            config,
            agent_requests_dir: None,
            scenarios: Vec::new(),
            active_sessions: HashMap::new(),
            observed_declared_tools: HashMap::new(),
            observed_declared_custom_tools: HashMap::new(),
            role_cache: HashMap::new(),
            tool_profiles: Arc::new(tool_profiles::ToolProfiles::new()),
            role_terminal_gates: std::sync::Mutex::new(HashMap::new()),
            last_response_hold: None,
        }
    }

    fn manager_tool_response(tool_name: &str) -> ProxyResponse {
        ProxyResponse::with_defaults(
            200,
            serde_json::json!({
                "output": [{
                    "type": "function_call",
                    "name": tool_name,
                    "call_id": format!("call-{tool_name}")
                }]
            }),
            HashMap::new(),
            None,
        )
    }

    #[tokio::test]
    async fn codex_forkless_cleanup_exec_flows_before_terminal_response() {
        let mut log = TestLog::new("codex_forkless_cleanup_exec_flows_before_terminal_response");
        let scenario = parse_scenario(
            r#"
name: forkless_cleanup_exec
timeline:
  - role: cleanup_agent
    userInputs:
      - relativeTime: 0
        input: "You are a disposable sub-agent. Wait for cancellation."
  - role: cleanup_agent
    agentToolUse:
      toolName: exec
      toolCallId: codex-cleanup-arm
      args:
        input: |
          const result = await tools.exec_command({cmd: "printf armed", login: false});
          text(result.output);
      result: "armed"
      status: ok
  - role: cleanup_agent
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: "armed and waiting for interrupt"
  - role: cleanup_agent
    complete: true
"#,
        );
        let mut session = ScenarioSession::new(
            "forkless-cleanup".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "0.144.1".to_string(),
            None,
        );
        session.role = Some("cleanup_agent".to_string());
        let agent_message = serde_json::json!({
            "type": "agent_message",
            "author": "/root",
            "recipient": "/root/cleanup_probe",
            "content": [
                {
                    "type": "input_text",
                    "text": "Message Type: NEW_TASK\nTask name: /root/cleanup_probe\nPayload:\n"
                },
                {
                    "type": "encrypted_content",
                    "encrypted_content":
                        "You are a disposable sub-agent. Wait for cancellation."
                }
            ]
        });
        let first_request = ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {
                        "type": "additional_tools",
                        "role": "developer",
                        "tools": [{"type": "custom", "name": "exec"}]
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": "stale parent context"
                    },
                    agent_message.clone()
                ]
            }),
            headers: HashMap::new(),
            request_id: "forkless-cleanup-first".to_string(),
            streaming: true,
        };

        let tool_response = session
            .process_request(&first_request, &scenario)
            .await
            .expect("forkless cleanup agent_message should produce its arm tool");
        let tool_sse = tool_response.sse_data.as_deref().expect("arm tool response should stream");
        writeln!(log.file, "streaming tool response:\n{tool_response:#?}")
            .expect("write streaming tool response log");
        assert!(response_contains_tool_call(&tool_response));
        assert!(
            tool_sse.contains("\"type\":\"custom_tool_call\"")
                && tool_sse.contains("\"name\":\"exec\"")
                && tool_sse.contains("codex-cleanup-arm")
                && tool_sse.contains("tools.exec_command")
                && !tool_sse.contains("\"name\":\"shell_command\""),
            "forkless Codex children must receive their declared custom exec tool"
        );

        let result_request = ProxyRequest {
            payload: serde_json::json!({
                "input": [
                    {
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "codex-cleanup-arm",
                        "input": "const result = await tools.exec_command({cmd: \"printf armed\"});"
                    },
                    {
                        "type": "custom_tool_call_output",
                        "call_id": "codex-cleanup-arm",
                        "output": "armed"
                    }
                ]
            }),
            request_id: "forkless-cleanup-result".to_string(),
            ..first_request
        };
        let terminal_response = session
            .process_request(&result_request, &scenario)
            .await
            .expect("completed exec ToolResult should advance to the terminal response");
        writeln!(log.file, "terminal response:\n{terminal_response:#?}")
            .expect("write terminal response log");
        assert!(!response_contains_tool_call(&terminal_response));
        assert!(
            terminal_response
                .sse_data
                .as_deref()
                .is_some_and(|sse| sse.contains("armed and waiting for interrupt")),
            "the response after the exec ToolResult must be terminal and useful"
        );
        let mut nonstreaming_session = ScenarioSession::new(
            "third-party-freeform".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Acp,
            "third-party".to_string(),
            None,
        );
        let custom_catalog = serde_json::json!({
            "tools": [{"type": "custom", "name": "exec"}]
        });
        nonstreaming_session.declared_tools =
            tool_profiles::DeclaredTools::from_request_payload(&custom_catalog);
        nonstreaming_session.declared_custom_tools = declared_custom_tool_names(&custom_catalog);
        let direct_exec = nonstreaming_session
            .map_response_tool_call(
                &ToolUseData {
                    tool_name: "exec".to_string(),
                    args: HashMap::from([(
                        "input".to_string(),
                        serde_yaml::Value::String("text('third-party')".to_string()),
                    )]),
                    tool_call_id: Some("third-party-exec".to_string()),
                    progress: None,
                    result: None,
                    status: None,
                    tool_execution: None,
                    meta: None,
                    verbatim: false,
                    capture: None,
                },
                None,
            )
            .expect("an exact live custom declaration should pass through for any agent family");
        let nonstreaming_response = nonstreaming_session
            .generate_api_response(
                AggregatedResponse {
                    tool_calls: vec![direct_exec.clone()],
                    ..Default::default()
                },
                ApiFormat::OpenAIResponses,
            )
            .expect("generate nonstreaming custom-tool response");
        writeln!(
            log.file,
            "third-party direct call:\n{direct_exec:#?}\nnonstreaming custom response:\n{nonstreaming_response:#?}"
        )
        .expect("write nonstreaming custom response log");
        assert_eq!(
            nonstreaming_response.payload["output"][0]["type"],
            "custom_tool_call"
        );
        assert_eq!(nonstreaming_response.payload["output"][0]["name"], "exec");
        assert_eq!(
            nonstreaming_response.payload["output"][0]["input"],
            "text('third-party')"
        );

        let function_catalog = serde_json::json!({
            "tools": [{
                "type": "function",
                "name": "exec",
                "parameters": {"type": "object", "properties": {"input": {"type": "string"}}}
            }]
        });
        nonstreaming_session.declared_tools =
            tool_profiles::DeclaredTools::from_request_payload(&function_catalog);
        nonstreaming_session.declared_custom_tools = declared_custom_tool_names(&function_catalog);
        let function_exec = nonstreaming_session
            .map_response_tool_call(
                &ToolUseData {
                    tool_name: "exec".to_string(),
                    args: HashMap::from([(
                        "input".to_string(),
                        serde_yaml::Value::String("not freeform".to_string()),
                    )]),
                    tool_call_id: Some("function-exec".to_string()),
                    progress: None,
                    result: None,
                    status: None,
                    tool_execution: None,
                    meta: None,
                    verbatim: false,
                    capture: None,
                },
                None,
            )
            .expect("an exact live function declaration should pass through");
        let function_response = nonstreaming_session
            .generate_api_response(
                AggregatedResponse {
                    tool_calls: vec![function_exec],
                    ..Default::default()
                },
                ApiFormat::OpenAIResponses,
            )
            .expect("generate nonstreaming function-tool response");
        writeln!(
            log.file,
            "nonstreaming function response:\n{function_response:#?}"
        )
        .expect("write nonstreaming function response log");
        assert_eq!(
            function_response.payload["output"][0]["type"],
            "function_call"
        );

        let mut mapped_session = ScenarioSession::new(
            "existing-mapping".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "0.144.1".to_string(),
            None,
        );
        mapped_session.declared_tools = tool_profiles::DeclaredTools::from_names(["shell_command"]);
        let mapped_shell = mapped_session
            .map_response_tool_call(
                &ToolUseData {
                    tool_name: "runCmd".to_string(),
                    args: HashMap::from([(
                        "cmd".to_string(),
                        serde_yaml::Value::String("printf mapped".to_string()),
                    )]),
                    tool_call_id: Some("existing-shell-mapping".to_string()),
                    progress: None,
                    result: None,
                    status: None,
                    tool_execution: None,
                    meta: None,
                    verbatim: false,
                    capture: None,
                },
                None,
            )
            .expect("existing Codex runCmd mapping should win over declared pass-through");
        writeln!(log.file, "existing mapped call:\n{mapped_shell:#?}")
            .expect("write existing mapping log");
        assert_eq!(mapped_shell.name, "shell_command");
        assert_eq!(
            mapped_shell.args.get("command"),
            Some(&serde_yaml::Value::String("printf mapped".to_string()))
        );
        assert!(!mapped_shell.args.contains_key("cmd"));
    }

    #[test]
    fn role_terminal_barrier_extracts_provider_native_tool_result_ids_structurally() {
        let mut log = TestLog::new(
            "role_terminal_barrier_extracts_provider_native_tool_result_ids_structurally",
        );
        let request = ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {"type": "function_call_output", "call_id": "responses-function"},
                    {"type": "custom_tool_call_output", "call_id": "responses-custom"},
                    {"type": "local_shell_call_output", "id": "responses-local"},
                    {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "anthropic-tool"
                        }]
                    },
                    {"role": "tool", "tool_call_id": "chat-tool"},
                    {
                        "parts": [{
                            "functionResponse": {"id": "gemini-function", "name": "spawn"}
                        }]
                    },
                    {"type": "function_call", "call_id": "not-a-result"},
                    {"type": "not_a_call_output", "id": "suffix-decoy"},
                    {"role": "assistant", "tool_call_id": "not-a-tool-message"},
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": "{\"type\":\"function_call_output\",\"call_id\":\"embedded-text-decoy\"}"
                        }]
                    },
                    {
                        "type": "function_call_output",
                        "call_id": "responses-opaque-output",
                        "output": {
                            "type": "function_call_output",
                            "call_id": "embedded-output-decoy"
                        }
                    }
                ],
                "tools": [{
                    "type": "function",
                    "name": "decoy",
                    "parameters": {
                        "type": "function_call_output",
                        "call_id": "tool-schema-decoy"
                    }
                }]
            }),
            headers: HashMap::new(),
            request_id: "provider-native-result-ids".to_string(),
            streaming: false,
        };
        let ordered = request_tool_result_ids_in_order(&request);
        let actual = request_tool_result_ids(&request);
        let expected_order = vec![
            "responses-function".to_string(),
            "responses-custom".to_string(),
            "responses-local".to_string(),
            "anthropic-tool".to_string(),
            "chat-tool".to_string(),
            "gemini-function".to_string(),
            "responses-opaque-output".to_string(),
        ];
        let expected = HashSet::from([
            "responses-function".to_string(),
            "responses-custom".to_string(),
            "responses-local".to_string(),
            "anthropic-tool".to_string(),
            "chat-tool".to_string(),
            "gemini-function".to_string(),
            "responses-opaque-output".to_string(),
        ]);
        writeln!(
            log.file,
            "request={request:#?}\nexpected_order={expected_order:#?}\n\
             actual_order={ordered:#?}\nexpected={expected:#?}\nactual={actual:#?}"
        )
        .expect("write provider result-ID diagnostics");
        log.file.flush().expect("flush provider result-ID diagnostics");
        assert_eq!(ordered, expected_order);
        assert_eq!(actual, expected);
    }

    #[test]
    fn role_terminal_barrier_selects_latest_trigger_from_cumulative_history() {
        let mut log =
            TestLog::new("role_terminal_barrier_selects_latest_trigger_from_cumulative_history");
        let scenario = parse_scenario(
            r#"
name: cumulative_parent_history
server:
  roles:
    a_older_child:
      promptContains: "older child"
      parentWaitsForTerminalAfterTool: older-spawn
      parentRole: main_agent
    z_latest_child:
      promptContains: "latest child"
      parentWaitsForTerminalAfterTool: latest-spawn
      parentRole: main_agent
    main_agent:
      matchApiKey: true
timeline: []
"#,
        );
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("cumulative-parent-history.yaml"),
        });
        let request = ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {
                        "type": "function_call_output",
                        "call_id": "older-spawn",
                        "output": {"agent_id": "child-1"}
                    },
                    {
                        "type": "function_call_output",
                        "call_id": "unrelated-result",
                        "output": "complete"
                    },
                    {
                        "type": "function_call_output",
                        "call_id": "latest-spawn",
                        "output": {"agent_id": "child-2"}
                    }
                ]
            }),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            request_id: "cumulative-parent-history".to_string(),
            streaming: false,
        };

        let ordered_result_ids = request_tool_result_ids_in_order(&request);
        let selected = player.parent_wait_for_child_terminal_handle(&request);
        writeln!(
            log.file,
            "scenario={:#?}\nrequest={request:#?}\nordered_result_ids={ordered_result_ids:#?}\n\
             selected_gate={selected:#?}",
            player.scenarios[0].scenario,
        )
        .expect("write cumulative role-terminal correlation diagnostics");
        log.file
            .flush()
            .expect("flush cumulative role-terminal correlation diagnostics");

        let selected = selected.expect("latest matching spawn result must select a gate");
        assert_eq!(selected.role_name, "z_latest_child");
        assert_eq!(selected.trigger_tool_use_id, "latest-spawn");
    }

    // ── verbatim, capture, var, hold, status any (Scenario-Format.md) ────────
    //
    // A real agent scripted through tools whose answers the scenario cannot
    // know: these play a scenario through the real `ScenarioPlayer` with
    // Anthropic-shaped requests as Claude Code sends them. No mocks: the only
    // stand-in is the request itself, built here as the agent would send it.

    /// A player for `yaml` that serves Claude Code, reading `vars_file`.
    fn scripted_player(yaml: &str, vars_file: Option<PathBuf>) -> ScenarioPlayer {
        let mut config = crate::config::ProxyConfig::default();
        config.scenario.agent_type = Some("claude".to_string());
        config.scenario.vars_file = vars_file;
        let mut player = make_player();
        player.config = Arc::new(RwLock::new(config));
        player.scenarios.push(ScenarioRecord {
            scenario: parse_scenario(yaml),
            path: PathBuf::from("scripted.yaml"),
        });
        player
    }

    /// An Anthropic Messages request from Claude Code with `messages`,
    /// declaring the tools `declared`.
    fn claude_request(messages: serde_json::Value, declared: &[&str]) -> ProxyRequest {
        let tools: Vec<_> = declared
            .iter()
            .map(|name| serde_json::json!({"name": name, "input_schema": {"type": "object"}}))
            .collect();
        ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({"model": "claude-sonnet-4-5", "messages": messages, "tools": tools}),
            headers: HashMap::from([("x-api-key".to_string(), "scripted-key".to_string())]),
            request_id: format!("scripted-{}", uuid::Uuid::new_v4()),
            streaming: false,
        }
    }

    /// The `(id, name, input)` of each tool use a response carries.
    fn tool_uses(response: &ProxyResponse) -> Vec<(String, String, serde_json::Value)> {
        response.payload["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_use")
            .map(|block| {
                (
                    block["id"].as_str().unwrap_or_default().to_string(),
                    block["name"].as_str().unwrap_or_default().to_string(),
                    block["input"].clone(),
                )
            })
            .collect()
    }

    /// The conversation after the agent ran `call_id` (`name`) and got `result`.
    fn after_tool(
        prompt: &str,
        call_id: &str,
        name: &str,
        result: serde_json::Value,
        is_error: bool,
    ) -> serde_json::Value {
        serde_json::json!([
            {"role": "user", "content": prompt},
            {"role": "assistant", "content": [{"type": "tool_use", "id": call_id, "name": name, "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id,
                                          "content": result, "is_error": is_error}]},
        ])
    }

    /// `verbatim: true` sends a tool the agent did not declare, under its own
    /// name and arguments; without it the same call is not sent (the control).
    #[tokio::test]
    async fn a_verbatim_tool_use_is_sent_as_written_even_when_not_offered() {
        let yaml = |verbatim: bool| {
            format!(
                r#"
name: verbatim
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'INVESTIGATE'
  - agentToolUse:
      toolName: mcp__codetracer__trace_info
      toolCallId: call-0
      verbatim: {verbatim}
      args:
        trace_path: '/traces/t'
        depth: 2
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'done'
"#
            )
        };
        let request = claude_request(
            serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
            &["Read", "Write"],
        );
        let mut player = scripted_player(&yaml(true), None);
        let sent = tool_uses(&player.play_request(&request).await.expect("verbatim turn"));
        let mut control = scripted_player(&yaml(false), None);
        let dropped = tool_uses(&control.play_request(&request).await.expect("control turn"));
        assert_eq!(
            sent,
            vec![(
                "call-0".to_string(),
                "mcp__codetracer__trace_info".to_string(),
                serde_json::json!({"trace_path": "/traces/t", "depth": 2})
            )]
        );
        assert!(
            dropped.is_empty(),
            "control: an undeclared, non-verbatim tool is not sent: {dropped:?}"
        );
    }

    const CAPTURE_SCENARIO: &str = r#"
name: capture
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'INVESTIGATE'
  - agentToolUse:
      toolName: mcp__codetracer__exec_script
      toolCallId: call-0
      verbatim: true
      status: any
      args:
        script: 'print(1)'
      capture:
        FAULT_FILE: '(?m)^FAULT (\S+) (\d+)$'
        LINE: '(?m)^FAULT \S+ (\d+)$'
        QUOTE: '(?m)^QUOTE (.*)$'
  # An empty response makes the Write a turn of its own: consecutive tool uses
  # are otherwise bundled into one response.
  - llmResponse: []
  - agentToolUse:
      toolName: Write
      toolCallId: call-1
      verbatim: true
      args:
        file_path: '/reports/${capture:FAULT_FILE}.json'
        content: '{"line": ${capture:LINE}, "quote": "${capture:QUOTE|json}"}'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'wrote ${capture:LINE}'
"#;

    /// A `${capture:…}` reads the result of the call that declared it, from
    /// the live request: pending (a retryable 503, the cursor kept) while the
    /// result does not match, then filled in, `|json` escaped, once it does.
    #[tokio::test]
    async fn a_capture_is_pending_until_the_tool_result_holds_it() {
        let mut log = TestLog::new("a_capture_is_pending_until_the_tool_result_holds_it");
        let mut player = scripted_player(CAPTURE_SCENARIO, None);
        let declared = ["Write", "mcp__codetracer__exec_script"];
        let first = player
            .play_request(&claude_request(
                serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
                &declared,
            ))
            .await
            .expect("first turn");
        assert_eq!(tool_uses(&first)[0].0, "call-0");

        let unmatched = claude_request(
            after_tool(
                "INVESTIGATE",
                "call-0",
                "mcp__codetracer__exec_script",
                serde_json::json!("no fault here"),
                false,
            ),
            &declared,
        );
        let pending = player.play_request(&unmatched).await.expect("a pending turn is an answer");
        let session = player.active_sessions.values().next().expect("one session");
        let cursor_while_pending = session.current_event_index;
        let served_while_pending = session.requests_served;
        // Retried: still pending, and still not counted.
        let pending_again = player.play_request(&unmatched).await.expect("retry answer");
        let session = player.active_sessions.values().next().expect("one session");
        assert_eq!(session.current_event_index, cursor_while_pending);
        assert_eq!(session.requests_served, served_while_pending);

        let quote = "a \"quoted\" \\ value";
        let matched = claude_request(
            after_tool(
                "INVESTIGATE",
                "call-0",
                "mcp__codetracer__exec_script",
                // The MCP form: a list of text blocks.
                serde_json::json!([{"type": "text", "text": "STEP 1\nFAULT /src/inventory.nim 42"},
                                   {"type": "text", "text": format!("QUOTE {quote}")}]),
                false,
            ),
            &declared,
        );
        let written = player.play_request(&matched).await.expect("the turn once the value exists");
        writeln!(log.file, "pending={pending:#?}\nwritten={written:#?}")
            .expect("write diagnostics");
        log.file.flush().expect("flush diagnostics");

        for answer in [&pending, &pending_again] {
            assert_eq!(answer.status, 503, "{answer:#?}");
            assert_eq!(
                answer.headers.get("retry-after").map(String::as_str),
                Some("1")
            );
            let message = answer.payload["error"]["message"].as_str().unwrap_or_default();
            // Which placeholder is reported first depends on the order the
            // arguments are resolved in; each one waits for call-0.
            assert!(
                message.contains("${capture:") && message.contains("\"call-0\""),
                "{message}"
            );
        }
        let calls = tool_uses(&written);
        assert_eq!(calls.len(), 1, "{written:#?}");
        let (id, name, input) = &calls[0];
        assert_eq!((id.as_str(), name.as_str()), ("call-1", "Write"));
        assert_eq!(input["file_path"], "/reports//src/inventory.nim.json");
        let content: serde_json::Value =
            serde_json::from_str(input["content"].as_str().expect("content is text"))
                .expect("content is JSON");
        assert_eq!(content, serde_json::json!({"line": 42, "quote": quote}));
    }

    /// A `${capture:…}` name no `capture` declares is an authoring error, not
    /// a value to wait for.
    #[tokio::test]
    async fn an_undeclared_capture_is_an_authoring_error() {
        let yaml = CAPTURE_SCENARIO.replace(
            "/reports/${capture:FAULT_FILE}.json",
            "/reports/${capture:NOT_DECLARED}.json",
        );
        assert_ne!(yaml, CAPTURE_SCENARIO);
        let mut player = scripted_player(&yaml, None);
        let declared = ["Write", "mcp__codetracer__exec_script"];
        player
            .play_request(&claude_request(
                serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
                &declared,
            ))
            .await
            .expect("first turn");
        let request = claude_request(
            after_tool(
                "INVESTIGATE",
                "call-0",
                "mcp__codetracer__exec_script",
                serde_json::json!("FAULT /a 1\nQUOTE q"),
                false,
            ),
            &declared,
        );
        let error = player.play_request(&request).await.expect_err("an undeclared capture");
        assert!(
            matches!(&error, Error::ScenarioAuthoring { message } if message.contains("NOT_DECLARED")),
            "{error:?}"
        );
    }

    /// A `${var:…}` is read from the variables file when the turn is served:
    /// pending while the file (or the name in it) is not there, then the value.
    #[tokio::test]
    async fn a_var_is_pending_until_the_variables_file_holds_it() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let vars = dir.path().join("vars.json");
        let mut player = scripted_player(
            r#"
name: vars
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'INVESTIGATE'
  - agentToolUse:
      toolName: Read
      toolCallId: call-0
      verbatim: true
      args:
        file_path: '${var:CANARY}'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'read ${var:CANARY|json}'
"#,
            Some(vars.clone()),
        );
        let request = claude_request(
            serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
            &["Read"],
        );
        let no_file = player.play_request(&request).await.expect("answer without the file");
        std::fs::write(&vars, r#"{"OTHER": "x"}"#).expect("write vars");
        let no_name = player.play_request(&request).await.expect("answer without the name");
        std::fs::write(&vars, r#"{"CANARY": "/reports/r1/canary"}"#).expect("write vars");
        let read = player.play_request(&request).await.expect("answer with the name");
        for answer in [&no_file, &no_name] {
            assert_eq!(answer.status, 503, "{answer:#?}");
            assert!(
                answer.payload["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("${var:CANARY}")
            );
        }
        assert_eq!(
            tool_uses(&read),
            vec![(
                "call-0".to_string(),
                "Read".to_string(),
                serde_json::json!({"file_path": "/reports/r1/canary"})
            )]
        );
    }

    /// A `hold` is taken with the response it belongs to, and only with it.
    #[tokio::test]
    async fn a_hold_is_taken_with_its_own_response_only() {
        let mut player = scripted_player(
            r#"
name: hold
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'INVESTIGATE'
  - agentToolUse:
      toolName: Read
      toolCallId: call-0
      verbatim: true
      args:
        file_path: '/a'
  - llmResponse:
      - hold:
          ms: 1500
      - assistant:
          - relativeTime: 0
            content: 'held'
  - agentToolUse:
      toolName: Read
      toolCallId: call-1
      verbatim: true
      args:
        file_path: '/b'
"#,
            None,
        );
        player
            .play_request(&claude_request(
                serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
                &["Read"],
            ))
            .await
            .expect("first turn");
        let unheld = player.take_response_hold();
        let held = player
            .play_request(&claude_request(
                after_tool(
                    "INVESTIGATE",
                    "call-0",
                    "Read",
                    serde_json::json!("hello"),
                    false,
                ),
                &["Read"],
            ))
            .await
            .expect("held turn");
        let hold = player.take_response_hold();
        let taken_twice = player.take_response_hold();
        assert_eq!(
            unheld, None,
            "control: a response without `hold` is not held"
        );
        assert_eq!(hold, Some(std::time::Duration::from_millis(1500)));
        assert_eq!(taken_twice, None);
        assert!(held.payload.to_string().contains("held"), "{held:#?}");
        // The call after the held turn is the next turn's, not bundled into it.
        assert!(tool_uses(&held).is_empty(), "{held:#?}");
    }

    /// `status: any` takes no position on the call's outcome: a failed result
    /// is answered with the next turn. The default (`ok`) refuses it.
    #[tokio::test]
    async fn status_any_lets_a_failed_result_through() {
        let yaml = |status: &str| {
            format!(
                r#"
name: status
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'INVESTIGATE'
  - agentToolUse:
      toolName: Write
      toolCallId: call-0
      verbatim: true
      {status}
      args:
        file_path: '/outside/x'
        content: 'x'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'after the refusal'
"#
            )
        };
        let start = claude_request(
            serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
            &["Write"],
        );
        let refused = claude_request(
            after_tool(
                "INVESTIGATE",
                "call-0",
                "Write",
                serde_json::json!("Error: permission denied: /outside/x"),
                true,
            ),
            &["Write"],
        );
        let mut any = scripted_player(&yaml("status: any"), None);
        any.play_request(&start).await.expect("first turn");
        let answered = any.play_request(&refused).await.expect("status any answers");
        let mut ok = scripted_player(&yaml(""), None);
        ok.play_request(&start).await.expect("first turn");
        let stopped = ok.play_request(&refused).await.expect_err("status ok refuses a failure");
        assert!(
            answered.payload.to_string().contains("after the refusal"),
            "{answered:#?}"
        );
        assert!(
            stopped.to_string().contains("expected status ok"),
            "{stopped}"
        );
    }

    /// `server.replayRetries`: a request sent again unchanged gets the answer
    /// it had, and the conversation's next request gets the next turn.
    /// Without it (the control) the retry takes the next turn.
    #[tokio::test]
    async fn replay_retries_answers_a_retry_with_the_same_turn() {
        let yaml = |replay: bool| {
            format!(
                r#"
name: retries
server:
  replayRetries: {replay}
timeline:
  - llmResponse: []
  - agentToolUse:
      toolName: Read
      toolCallId: call-0
      verbatim: true
      args:
        file_path: '/a'
  - llmResponse: []
  - agentToolUse:
      toolName: Read
      toolCallId: call-1
      verbatim: true
      args:
        file_path: '/b'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'done'
"#
            )
        };
        let opening = claude_request(
            serde_json::json!([{"role": "user", "content": "INVESTIGATE"}]),
            &["Read"],
        );
        let next = claude_request(
            after_tool(
                "INVESTIGATE",
                "call-0",
                "Read",
                serde_json::json!("a"),
                false,
            ),
            &["Read"],
        );
        let ids = |response: &ProxyResponse| {
            tool_uses(response).into_iter().map(|c| c.0).collect::<Vec<_>>()
        };

        let mut player = scripted_player(&yaml(true), None);
        let first = ids(&player.play_request(&opening).await.expect("first"));
        let retried = ids(&player.play_request(&opening).await.expect("retry"));
        let second = ids(&player.play_request(&next).await.expect("next turn"));
        let mut control = scripted_player(&yaml(false), None);
        let control_first = ids(&control.play_request(&opening).await.expect("first"));
        let control_retried = ids(&control.play_request(&opening).await.expect("retry"));

        assert_eq!(first, vec!["call-0"]);
        assert_eq!(
            retried,
            vec!["call-0"],
            "a retry is answered with the same turn"
        );
        assert_eq!(
            second,
            vec!["call-1"],
            "the next request still gets the next turn"
        );
        assert_eq!(control_first, vec!["call-0"]);
        assert_eq!(
            control_retried,
            vec!["call-1"],
            "control: without replayRetries a retry takes the next turn"
        );
    }

    /// The request log's key digest: the SHA-256 of the key the session is
    /// keyed by, in the same header order, and none without a key.
    #[test]
    fn the_api_key_digest_follows_the_session_key() {
        use sha2::Digest as _;
        let with = |headers: &[(&str, &str)]| ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({}),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            request_id: "digest".to_string(),
            streaming: false,
        };
        let digest = |key: &str| hex::encode(sha2::Sha256::digest(key.as_bytes()));
        assert_eq!(
            request_api_key_sha256(&with(&[("x-api-key", "k-anthropic")])),
            Some(digest("k-anthropic"))
        );
        assert_eq!(
            request_api_key_sha256(&with(&[
                ("x-api-key", "k-anthropic"),
                ("authorization", "Bearer k-bearer")
            ])),
            Some(digest("k-bearer"))
        );
        assert_eq!(request_api_key_sha256(&with(&[])), None);
        assert_ne!(digest("k-anthropic"), digest("k-bearer"));
    }

    /// `responseDelayMs` is read off the role the request is served under, and
    /// only off that role: a request routed to an undelayed role gets no delay.
    #[test]
    fn response_delay_is_read_from_the_requests_role() {
        let mut log = TestLog::new("response_delay_is_read_from_the_requests_role");
        let scenario = parse_scenario(
            r#"
name: role_response_delay
server:
  roles:
    main_agent:
      matchApiKey: true
    slow_fork:
      promptContains: "FORK-QUESTION"
      responseDelayMs: 1500
timeline: []
"#,
        );
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("role-response-delay.yaml"),
        });
        let request_with = |text: &str| ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{"role": "user", "content": text}]
            }),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            request_id: format!("delay-{text}"),
            streaming: false,
        };
        let fork = player.response_delay_for_request(&request_with("FORK-QUESTION-1: why?"));
        let parent = player.response_delay_for_request(&request_with("PARENT-TURN-1"));
        writeln!(log.file, "fork={fork:?} parent={parent:?}").expect("write delay diagnostics");
        log.file.flush().expect("flush delay diagnostics");
        assert_eq!(fork, Some(std::time::Duration::from_millis(1500)));
        assert_eq!(parent, None);
    }

    /// EP16: a `compaction: true` role answers remote compactions — v2 (a
    /// `compaction_trigger` item, streamed or not) and v1 (the
    /// `/responses/compact` endpoint the test server stamps) — whatever key
    /// sent them, with its scripted text as the `compaction` item's
    /// `encrypted_content`, in order; and the conversation's next turn is still
    /// the conversation's, even under Codex's per-thread role cache.
    #[tokio::test]
    async fn compaction_role_answers_remote_compactions_and_is_not_cached() {
        let mut log = TestLog::new("compaction_role_answers_remote_compactions_and_is_not_cached");
        let scenario = parse_scenario(
            r#"
name: remote_compaction
server:
  roles:
    main_agent:
      matchApiKey: true
    compactor:
      compaction: true
timeline:
  - role: main_agent
    userInputs:
      - relativeTime: 0
        input: 'TURN-1'
  - role: main_agent
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'ANSWER-1'
  - role: compactor
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'SUMMARY-V2'
  - role: compactor
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'SUMMARY-V1'
  - role: compactor
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'SUMMARY-V2-STREAMED'
  - role: main_agent
    userInputs:
      - relativeTime: 0
        input: 'TURN-2'
  - role: main_agent
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'ANSWER-2'
"#,
        );
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("remote-compaction.yaml"),
        });
        let request = |input: serde_json::Value, v1: bool, streaming: bool| {
            let mut headers = HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]);
            if v1 {
                headers.insert(
                    crate::compaction::REQUEST_ENDPOINT_HEADER.to_string(),
                    crate::compaction::RESPONSES_COMPACT_PATH.to_string(),
                );
            }
            ProxyRequest {
                client_format: ApiFormat::OpenAIResponses,
                mode: crate::proxy::ProxyMode::Scenario,
                payload: serde_json::json!({
                    "input": input,
                    "client_metadata": {"thread_id": "thread-1"},
                }),
                headers,
                request_id: format!("compaction-{}", uuid::Uuid::new_v4()),
                streaming,
            }
        };
        let user = |text: &str| {
            serde_json::json!({"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": text}]})
        };
        let reply_text = |response: &ProxyResponse| response.payload.to_string();

        let first = player
            .play_request(&request(serde_json::json!([user("TURN-1")]), false, false))
            .await
            .unwrap();
        let v2 = player
            .play_request(&request(
                serde_json::json!([user("TURN-1"), {"type": "compaction_trigger"}]),
                false,
                false,
            ))
            .await
            .unwrap();
        let v1 = player
            .play_request(&request(serde_json::json!([user("TURN-1")]), true, false))
            .await
            .unwrap();
        let streamed = player
            .play_request(&request(
                serde_json::json!([{"type": "compaction_trigger"}]),
                false,
                true,
            ))
            .await
            .unwrap();
        let next = player
            .play_request(&request(
                serde_json::json!([
                    {"type": "compaction", "encrypted_content": "SUMMARY-V2"},
                    user("TURN-2")
                ]),
                false,
                false,
            ))
            .await
            .unwrap();
        writeln!(
            log.file,
            "first={first:#?}\nv2={v2:#?}\nv1={v1:#?}\nstreamed={streamed:#?}\nnext={next:#?}"
        )
        .expect("write compaction diagnostics");
        log.file.flush().expect("flush compaction diagnostics");

        assert!(
            reply_text(&first).contains("ANSWER-1"),
            "{}",
            reply_text(&first)
        );
        assert_eq!(v2.payload["output"][0]["type"], "compaction");
        assert_eq!(v2.payload["output"][0]["encrypted_content"], "SUMMARY-V2");
        assert_eq!(v2.payload["status"], "completed");
        assert_eq!(
            v1.payload,
            serde_json::json!({"output": [{
                "type": "compaction",
                "id": v1.payload["output"][0]["id"],
                "encrypted_content": "SUMMARY-V1",
            }]})
        );
        let sse = streamed.sse_data.as_deref().expect("a streamed compaction is SSE");
        assert!(
            sse.contains("response.output_item.done") && sse.contains("SUMMARY-V2-STREAMED"),
            "{sse}"
        );
        assert!(sse.contains("response.completed"), "{sse}");
        assert!(
            reply_text(&next).contains("ANSWER-2"),
            "the turn after a compaction belongs to the conversation: {}",
            reply_text(&next)
        );
    }

    /// EP16: a request a compaction role answers is never taken by the
    /// utility classifier, however summarisation-like it reads.
    #[tokio::test]
    async fn compaction_role_bypasses_the_utility_classifier() {
        let scenario = parse_scenario(
            r#"
name: local_compaction
server:
  roles:
    main_agent:
      matchApiKey: true
    compactor:
      compaction: true
      promptContains: 'EP16-INSTRUCTIONS'
timeline:
  - role: compactor
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'SCRIPTED-SUMMARY'
"#,
        );
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("local-compaction.yaml"),
        });
        let response = player
            .play_request(&ProxyRequest {
                client_format: ApiFormat::Anthropic,
                mode: crate::proxy::ProxyMode::Scenario,
                payload: serde_json::json!({"messages": [
                    {"role": "user", "content": "TURN-1"},
                    {"role": "assistant", "content": "ANSWER-1"},
                    {"role": "user", "content": "Please summarize the conversation. EP16-INSTRUCTIONS"}
                ]}),
                headers: HashMap::from([(
                    "authorization".to_string(),
                    "Bearer test-key-main_agent".to_string(),
                )]),
                request_id: "local-compaction".to_string(),
                streaming: false,
            })
            .await
            .unwrap();
        assert!(
            response.payload.to_string().contains("SCRIPTED-SUMMARY"),
            "{}",
            response.payload
        );
    }

    #[test]
    fn role_terminal_barrier_rejects_ambiguous_or_unowned_configuration() {
        let mut log =
            TestLog::new("role_terminal_barrier_rejects_ambiguous_or_unowned_configuration");
        let cases = [
            (
                "missing parent role",
                r#"
name: missing_parent
server:
  roles:
    child:
      promptContains: 'child work'
      parentWaitsForTerminalAfterTool: child-spawn
    main_agent:
      matchApiKey: true
timeline:
  - role: main_agent
    agentToolUse:
      toolName: task
      toolCallId: child-spawn
      args: {}
"#,
                "without parentRole",
            ),
            (
                "unknown parent role",
                r#"
name: unknown_parent
server:
  roles:
    child:
      promptContains: 'child work'
      parentWaitsForTerminalAfterTool: child-spawn
      parentRole: missing_parent
    main_agent:
      matchApiKey: true
timeline:
  - role: main_agent
    agentToolUse:
      toolName: task
      toolCallId: child-spawn
      args: {}
"#,
                "unknown parentRole",
            ),
            (
                "trigger owned by a sibling",
                r#"
name: sibling_owned_trigger
server:
  roles:
    child:
      promptContains: 'child work'
      parentWaitsForTerminalAfterTool: child-spawn
      parentRole: main_agent
    main_agent:
      matchApiKey: true
    sibling:
      promptContains: 'sibling work'
timeline:
  - role: sibling
    agentToolUse:
      toolName: task
      toolCallId: child-spawn
      args: {}
"#,
                "owned by parentRole",
            ),
            (
                "trigger shared between children",
                r#"
name: shared_trigger
server:
  roles:
    first_child:
      promptContains: 'first child work'
      parentWaitsForTerminalAfterTool: child-spawn
      parentRole: main_agent
    second_child:
      promptContains: 'second child work'
      parentWaitsForTerminalAfterTool: child-spawn
      parentRole: main_agent
    main_agent:
      matchApiKey: true
timeline:
  - role: main_agent
    agentToolUse:
      toolName: task
      toolCallId: child-spawn
      args: {}
"#,
                "share terminal barrier tool-call ID",
            ),
            (
                "interrupt hold without a barrier",
                r#"
name: unbound_interrupt_hold
server:
  roles:
    child:
      promptContains: 'child work'
      holdUntilInterrupt: true
    main_agent:
      matchApiKey: true
timeline: []
"#,
                "holdUntilInterrupt without parentWaitsForTerminalAfterTool",
            ),
        ];

        let results = cases
            .iter()
            .map(|(name, source, expected)| {
                let scenario = parse_scenario(source);
                let result = ScenarioPlayer::validate_scenario(&scenario)
                    .err()
                    .map(|error| error.to_string());
                (name, source, expected, scenario, result)
            })
            .collect::<Vec<_>>();
        log.record("invalid role-terminal cases", &results);

        for (name, _, expected, _, result) in results {
            let result = result
                .unwrap_or_else(|| panic!("{name} was accepted despite invalid configuration"));
            assert!(
                result.contains(expected),
                "{name} produced an unexpected validation error: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn role_terminal_barrier_correlates_parent_and_child_without_arrival_races() {
        let mut log =
            TestLog::new("role_terminal_barrier_correlates_parent_and_child_without_arrival_races");
        let scenario = parse_scenario(
            r#"
name: interrupt_held_cleanup
server:
  roles:
    cleanup:
      promptContains: "disposable cleanup"
      parentWaitsForTerminalAfterTool: cleanup-spawn
      parentRole: main_agent
      holdUntilInterrupt: true
    main_agent:
      matchApiKey: true
timeline:
  - role: main_agent
    agentToolUse:
      toolName: task
      toolCallId: cleanup-spawn
      args: { task_name: cleanup }
  - role: cleanup
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: "cleanup terminal"
  - role: cleanup
    complete: true
"#,
        );
        log.record("scenario before validation", &scenario);
        ScenarioPlayer::validate_scenario(&scenario)
            .expect("role-terminal scenario should satisfy structural validation");
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("interrupt-held-cleanup.yaml"),
        });
        let mut cleanup_session = ScenarioSession::new(
            "test-key-main_agent::cleanup".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "test".to_string(),
            None,
        );
        cleanup_session.role = Some("cleanup".to_string());
        cleanup_session.scenario_started = true;
        cleanup_session.current_event_index = 0;
        player.active_sessions.insert(
            scenario_session_key("test-key-main_agent", Some("cleanup")),
            cleanup_session,
        );
        let cleanup_request = ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({}),
            headers: HashMap::from([
                (
                    "x-scenario-prompt".to_string(),
                    "disposable cleanup".to_string(),
                ),
                (
                    "authorization".to_string(),
                    "Bearer test-key-main_agent".to_string(),
                ),
            ]),
            request_id: "cleanup-response-hold".to_string(),
            streaming: false,
        };
        let parent_spawn_result_request = ProxyRequest {
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": "cleanup-spawn",
                    "output": {"agent_id": "child-1"}
                }]
            }),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            ..cleanup_request.clone()
        };
        log.record("cleanup request", &cleanup_request);
        log.record("parent spawn-result request", &parent_spawn_result_request);
        let parent_gate = player
            .parent_wait_for_child_terminal_handle(&parent_spawn_result_request)
            .expect("parent spawn result must select the cleanup gate before child startup");
        let parent_gate_diagnostics = parent_gate.clone();
        let isolated_parent_request = ProxyRequest {
            headers: HashMap::from([
                (
                    "authorization".to_string(),
                    "Bearer isolated-session".to_string(),
                ),
                ("x-ah-e2e-role".to_string(), "main_agent".to_string()),
            ]),
            ..parent_spawn_result_request.clone()
        };
        log.record("isolated parent request", &isolated_parent_request);
        let isolated_gate = player
            .parent_wait_for_child_terminal_handle(&isolated_parent_request)
            .expect("another session must receive an independent cleanup gate");
        writeln!(
            log.file,
            "scenario={:#?}\ncleanup_request={cleanup_request:#?}\n\
             parent_spawn_result_request={parent_spawn_result_request:#?}\n\
             isolated_parent_request={isolated_parent_request:#?}\n\
             parent_result_ids={:#?}\nchild_result_ids={:#?}\n\
             parent_session_id={:?}\nchild_session_id={:?}\n\
             parent_gate_role={:?}\nparent_gate_trigger={:?}\n\
             parent_gate_state={:?}\nisolated_gate_state={:?}",
            player.scenarios[0].scenario,
            request_tool_result_ids(&parent_spawn_result_request),
            request_tool_result_ids(&cleanup_request),
            player.extract_session_id(&parent_spawn_result_request),
            player.extract_session_id(&cleanup_request),
            parent_gate_diagnostics.role_name,
            parent_gate_diagnostics.trigger_tool_use_id,
            parent_gate_diagnostics.gate.diagnostic_state(),
            isolated_gate.gate.diagnostic_state(),
        )
        .expect("write initial role-terminal barrier diagnostics");
        log.file.flush().expect("flush initial barrier diagnostics");
        assert!(
            !Arc::ptr_eq(&parent_gate.gate, &isolated_gate.gate),
            "role terminal gates must be isolated by session"
        );
        let parent_waiter = tokio::spawn(async move {
            parent_gate.wait_for_terminal_ready(std::time::Duration::from_secs(5)).await
        });
        tokio::task::yield_now().await;
        assert!(
            !parent_waiter.is_finished(),
            "parent result must wait even when it arrives before child startup"
        );

        let premature_terminal_response = ProxyResponse::with_defaults(
            200,
            serde_json::json!({"output": []}),
            HashMap::new(),
            None,
        );
        log.record("premature terminal response", &premature_terminal_response);
        assert!(
            player
                .request_post_response_hold_handle(&cleanup_request, &premature_terminal_response)
                .is_none(),
            "a tool-free response before the role cursor reaches terminal must not open the gate"
        );
        let error_terminal_response = ProxyResponse::with_defaults(
            500,
            serde_json::json!({"error": {"message": "scripted failure"}}),
            HashMap::new(),
            None,
        );
        log.record("error terminal response", &error_terminal_response);
        assert!(
            player
                .request_post_response_hold_handle(&cleanup_request, &error_terminal_response)
                .is_none(),
            "an error response must not satisfy a role-terminal barrier"
        );

        let nonstreaming_tool_response = manager_tool_response("shell_command");
        log.record("nonstreaming tool response", &nonstreaming_tool_response);
        assert!(response_contains_tool_call(&nonstreaming_tool_response));
        assert!(
            player
                .request_post_response_hold_handle(&cleanup_request, &nonstreaming_tool_response,)
                .is_none(),
            "nonstreaming tool responses must flow before the interrupt hold"
        );

        let streaming_tool_response = ProxyResponse::with_defaults(
            200,
            serde_json::json!({}),
            HashMap::new(),
            Some(format!(
                "data: {}\n\n",
                serde_json::json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "function_call",
                        "name": "shell_command",
                        "call_id": "call-streaming-tool"
                    }
                })
            )),
        );
        log.record("streaming tool response", &streaming_tool_response);
        assert!(response_contains_tool_call(&streaming_tool_response));
        assert!(
            player
                .request_post_response_hold_handle(&cleanup_request, &streaming_tool_response)
                .is_none(),
            "streaming tool responses must flow before the interrupt hold"
        );
        let cached_child_request = ProxyRequest {
            payload: serde_json::json!({
                "prompt_cache_key": "cleanup-cache",
                "input": [
                    {
                        "type": "function_call_output",
                        "call_id": "cleanup-spawn",
                        "output": {"agent_id": "child-1"}
                    },
                    {
                        "type": "function_call_output",
                        "call_id": "codex-cleanup-arm",
                        "output": "armed"
                    }
                ]
            }),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            ..cleanup_request.clone()
        };
        let cached_session_id = player
            .extract_session_id(&cached_child_request)
            .expect("derive cached child session id");
        let cached_role_key =
            ScenarioPlayer::role_cache_key(&cached_child_request, &cached_session_id)
                .expect("prompt-cache request must produce a role-cache key");
        player.role_cache.insert(cached_role_key, "cleanup".to_string());
        log.record("prompt-cache child request", &cached_child_request);
        assert!(
            player.parent_wait_for_child_terminal_handle(&cached_child_request).is_none(),
            "a prompt-cache-identified held child must be allowed to submit its ToolResult follow-up"
        );
        tokio::task::yield_now().await;
        log.record(
            "gate after sibling interrupt and follow-up",
            &parent_gate_diagnostics.gate.diagnostic_state(),
        );
        assert!(
            !parent_waiter.is_finished(),
            "the parent gate must remain closed until the child reaches terminal"
        );

        let terminal_response = ProxyResponse::with_defaults(
            200,
            serde_json::json!({
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "armed and waiting"}]
                }]
            }),
            HashMap::new(),
            None,
        );
        player
            .active_sessions
            .get_mut(&scenario_session_key(
                "test-key-main_agent",
                Some("cleanup"),
            ))
            .expect("cleanup session should exist")
            .current_event_index = 2;
        log.record("terminal response", &terminal_response);
        assert!(!response_contains_tool_call(&terminal_response));
        let terminal_hold = player
            .request_post_response_hold_handle(&cleanup_request, &terminal_response)
            .expect("the matching role's nonstreaming terminal response must be held");
        writeln!(
            log.file,
            "after terminal child response:\nresponse={terminal_response:#?}\n\
             terminal_hold_selected=true\nparent_gate_state={:?}\n\
             correlated_parent_gate={:#?}",
            parent_gate_diagnostics.gate.diagnostic_state(),
            player.parent_wait_for_child_terminal_handle(&parent_spawn_result_request),
        )
        .expect("write terminal barrier diagnostics");
        log.file.flush().expect("flush terminal barrier diagnostics");
        tokio::time::timeout(std::time::Duration::from_secs(1), parent_waiter)
            .await
            .expect("terminal child response must open the parent gate")
            .expect("parent gate waiter must not panic")
            .expect("parent gate must open successfully");
        assert!(
            player
                .parent_wait_for_child_terminal_handle(&parent_spawn_result_request)
                .is_some(),
            "stable result correlation must continue to select the now-ready gate"
        );
        assert!(
            player
                .request_post_response_hold_handle(
                    &parent_spawn_result_request,
                    &terminal_response,
                )
                .is_none(),
            "terminal responses from roles without holdUntilInterrupt must flow"
        );

        let streaming_terminal_response = ProxyResponse::with_defaults(
            200,
            serde_json::json!({}),
            HashMap::new(),
            Some(format!(
                "data: {}\n\ndata: [DONE]\n\n",
                serde_json::json!({
                    "type": "response.output_text.done",
                    "text": "armed and waiting"
                })
            )),
        );
        log.record("streaming terminal response", &streaming_terminal_response);
        assert!(!response_contains_tool_call(&streaming_terminal_response));
        assert!(
            player
                .request_post_response_hold_handle(&cleanup_request, &streaming_terminal_response,)
                .is_some(),
            "the matching role's streaming terminal response must be held"
        );
        writeln!(
            log.file,
            "parent request:\n{parent_spawn_result_request:#?}\n\
             nonstreaming tool:\n{nonstreaming_tool_response:#?}\n\
             streaming tool:\n{streaming_tool_response:#?}\n\
             nonstreaming terminal:\n{terminal_response:#?}\n\
             streaming terminal:\n{streaming_terminal_response:#?}"
        )
        .expect("write test log");

        let held_response = terminal_hold.clone();
        let release_waiter = tokio::spawn(async move {
            held_response.hold_until_released(std::time::Duration::from_secs(5)).await
        });
        player.note_parent_turn_for_interrupt_holds(
            &player.scenarios[0].scenario,
            Some("sibling_agent"),
            "test-key-main_agent",
            &manager_tool_response("interrupt_agent"),
        );
        player.note_parent_turn_for_interrupt_holds(
            &player.scenarios[0].scenario,
            Some("sibling_agent"),
            "test-key-main_agent",
            &ProxyResponse::with_defaults(
                200,
                serde_json::json!({"output": []}),
                HashMap::new(),
                None,
            ),
        );
        tokio::task::yield_now().await;
        log.record(
            "gate after parent interrupt response",
            &parent_gate_diagnostics.gate.diagnostic_state(),
        );
        assert!(
            !release_waiter.is_finished(),
            "a sibling role must not release another role's held terminal response"
        );
        player.note_parent_turn_for_interrupt_holds(
            &player.scenarios[0].scenario,
            Some("main_agent"),
            "test-key-main_agent",
            &manager_tool_response("interrupt_agent"),
        );
        tokio::task::yield_now().await;
        assert!(
            !release_waiter.is_finished(),
            "serving interrupt_agent must not release the child before its execution turn"
        );
        player.note_parent_turn_for_interrupt_holds(
            &player.scenarios[0].scenario,
            Some("main_agent"),
            "test-key-main_agent",
            &ProxyResponse::with_defaults(
                200,
                serde_json::json!({"output": []}),
                HashMap::new(),
                None,
            ),
        );
        log.record(
            "gate after parent execution turn",
            &parent_gate_diagnostics.gate.diagnostic_state(),
        );
        tokio::time::timeout(std::time::Duration::from_millis(250), release_waiter)
            .await
            .expect("the bound parent's post-interrupt turn should release the child")
            .expect("release waiter must not panic")
            .expect("held response must release successfully");
    }

    #[tokio::test]
    async fn cleanup_response_hold_waits_through_interrupt_execution_turn() {
        let mut log = TestLog::new("cleanup_response_hold_waits_through_interrupt_execution_turn");
        let hold = Arc::new(RoleTerminalGate::new());
        let waiter_hold = hold.clone();
        let waiter = tokio::spawn(async move {
            waiter_hold.hold_until_released(std::time::Duration::from_secs(5)).await
        });
        tokio::task::yield_now().await;

        hold.note_parent_turn(&manager_tool_response("interrupt_agent"));
        tokio::task::yield_now().await;
        log.record("gate after interrupt response", &hold.diagnostic_state());
        assert!(
            !waiter.is_finished(),
            "cleanup response released before interrupt_agent executed"
        );
        writeln!(log.file, "cleanup response remained held on interrupt turn")
            .expect("write test log");

        hold.note_parent_turn(&ProxyResponse::with_defaults(
            200,
            serde_json::json!({"output": []}),
            HashMap::new(),
            None,
        ));
        log.record("gate after execution follow-up", &hold.diagnostic_state());
        tokio::time::timeout(std::time::Duration::from_millis(250), waiter)
            .await
            .expect("cleanup response should release on the following parent turn")
            .expect("cleanup hold task should not panic")
            .expect("cleanup response hold should release successfully");
        writeln!(log.file, "cleanup response released after interrupt turn")
            .expect("write test log");
    }

    #[tokio::test]
    async fn codex_websocket_warmup_catalog_is_retained_for_followup_turns() {
        let mut player = make_player();
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "generate": false,
                "input": [{
                    "type": "additional_tools",
                    "tools": [{
                        "type": "namespace",
                        "name": "collaboration",
                        "tools": [{
                            "type": "function",
                            "name": "wait_agent",
                            "parameters": {
                                "type": "object",
                                "properties": {
                                    "timeout_ms": { "type": "number" }
                                },
                                "additionalProperties": false
                            }
                        }]
                    }]
                }]
            }),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            request_id: "codex-warmup-catalog".to_string(),
            streaming: true,
        };

        player
            .log_observed_request(&request)
            .await
            .expect("observe Codex warmup without advancing playback");
        let declared = player
            .observed_declared_tools
            .get("test-key-main_agent")
            .expect("warmup catalog should be retained by API-key session");
        let args = HashMap::from([
            (
                "targets".to_string(),
                serde_yaml::Value::Sequence(vec![serde_yaml::Value::String(
                    "/root/validation_tests".to_string(),
                )]),
            ),
            (
                "timeout_ms".to_string(),
                serde_yaml::Value::Number(serde_yaml::Number::from(30_000)),
            ),
        ]);
        let call = player
            .tool_profiles
            .map_tool_call_for_declared(
                tool_profiles::AgentSoftware::Codex,
                "wait_agent",
                &args,
                Some("codex-wait-tests"),
                declared,
            )
            .expect("retained catalog should reconcile wait_agent");

        let mut log = TestLog::new("codex_websocket_warmup_catalog_retained");
        writeln!(
            log.file,
            "retained={declared:#?}\nreconciled_call={call:#?}"
        )
        .expect("write warmup retention regression log");
        assert!(
            declared.contains("wait_agent"),
            "retained catalog log={}",
            log.path.display()
        );
        assert_eq!(
            call.args.get("timeout_ms"),
            args.get("timeout_ms"),
            "retained catalog log={}",
            log.path.display()
        );
        assert!(
            !call.args.contains_key("targets"),
            "retained current Codex schema must remove legacy targets; log={}",
            log.path.display()
        );
    }

    /// The canonical Anthropic-style request envelope used by the fixture tests:
    /// a `tools` array plus lots of volatile envelope fields the fixture must
    /// discard. `system`/sampling/beta values are parameterized so a "volatile
    /// change" variant can differ in everything BUT the tool definitions.
    fn request_with_tools(
        tools: serde_json::Value,
        system: &str,
        temperature: f64,
    ) -> serde_json::Value {
        serde_json::json!({
            "model": "claude-sonnet-4",
            "system": system,
            "messages": [{"role": "user", "content": "hello"}],
            "temperature": temperature,
            "top_p": 0.9,
            "max_tokens": 4096,
            "stream": true,
            "anthropic_beta": ["prompt-caching-2024-07-31"],
            "metadata": {"user_id": "abc123"},
            "tools": tools,
        })
    }

    fn bash_tool() -> serde_json::Value {
        serde_json::json!({
            "name": "Bash",
            "description": "Run a shell command",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "the command"},
                    "timeout": {"type": "number"}
                },
                "required": ["command"]
            },
            "cache_control": {"type": "ephemeral"}
        })
    }

    fn read_tool() -> serde_json::Value {
        serde_json::json!({
            "name": "Read",
            "description": "Read a file",
            "input_schema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }
        })
    }

    /// An `inStream` error turns a scripted Responses stream into the
    /// provider's mid-stream failure: the deltas stay, nothing is completed,
    /// and `response.failed` carries the scripted code, message and delay.
    #[test]
    fn in_stream_error_interrupts_the_scripted_stream() {
        let event = |kind: &str, extra: JsonValue| {
            let mut value = json!({"type": kind, "sequence_number": 0});
            for (key, field) in extra.as_object().unwrap() {
                value[key] = field.clone();
            }
            format!("event: {kind}\ndata: {value}\n\n")
        };
        let sse = [
            event(
                "response.created",
                json!({"response": {"id": "resp-1", "model": "m"}}),
            ),
            event(
                "response.output_text.delta",
                json!({"delta": "partial", "sequence_number": 1}),
            ),
            event(
                "response.output_text.done",
                json!({"text": "partial", "sequence_number": 2}),
            ),
            event(
                "response.output_item.done",
                json!({"item": {}, "sequence_number": 3}),
            ),
            event(
                "response.completed",
                json!({"response": {"id": "resp-1"}, "sequence_number": 4}),
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let error = ErrorData {
            error_type: "server_error".to_string(),
            status_code: None,
            message: "busy".to_string(),
            details: None,
            retry_after_seconds: Some(3),
            code: Some("server_is_overloaded".to_string()),
            in_stream: true,
            repeat_for_ms: None,
        };
        let failed = responses_stream_failed_instead_of_completed(&sse, &error);
        assert!(failed.contains("response.output_text.delta"), "{failed}");
        for absent in [
            "output_text.done",
            "output_item.done",
            "response.completed",
            "[DONE]",
        ] {
            assert!(
                !failed.contains(absent),
                "{absent} must be dropped: {failed}"
            );
        }
        let last = failed.trim_end().rsplit("\n\n").next().unwrap();
        assert!(last.starts_with("event: response.failed\n"), "{last}");
        let data: JsonValue =
            serde_json::from_str(last.lines().find_map(|l| l.strip_prefix("data: ")).unwrap())
                .unwrap();
        assert_eq!(data["response"]["id"], "resp-1");
        assert_eq!(data["response"]["status"], "failed");
        assert_eq!(data["response"]["error"]["code"], "server_is_overloaded");
        assert_eq!(data["response"]["error"]["message"], "busy");
        assert_eq!(data["response"]["error"]["headers"]["retry-after"], "3");
        assert_eq!(
            data["sequence_number"], 2,
            "contiguous with the events kept"
        );
    }

    /// Codex 0.144 moved its WebSocket tool catalog from the request root to a
    /// developer input on the one-time warmup frame. The captured fixture must
    /// remain identical across the HTTP and WebSocket representations.
    #[test]
    fn test_fixture_extracts_codex_websocket_warmup_tools() {
        let top_level =
            request_with_tools(serde_json::json!([bash_tool(), read_tool()]), "system", 0.0);
        let warmup = serde_json::json!({
            "generate": false,
            "input": [{
                "role": "developer",
                "tools": [bash_tool(), read_tool()]
            }]
        });

        assert_eq!(
            canonical_tool_definitions(&warmup),
            canonical_tool_definitions(&top_level),
            "nested WebSocket warmup tools should produce the canonical fixture"
        );

        let dir = tempfile::TempDir::new().expect("temp dir");
        let fixture = dir.path().join("tools.json");
        assert!(
            write_tool_definitions_fixture(&fixture, &warmup).expect("capture warmup tools"),
            "a warmup tool catalog should create a fixture"
        );
        assert!(fixture.exists());
    }

    /// Verifies a captured request whose system prompt, sampling params, and
    /// key/tool ordering all differ — but whose tool definitions are identical —
    /// does NOT rewrite the fixture.
    ///
    /// @tag agent-request-fixtures
    /// @spec specs/Agent-Request-Fixtures.md
    #[test]
    fn test_fixture_stable_under_volatile_request_changes() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let fixture = dir.path().join("request.json");

        // First capture: two tools in [Bash, Read] order, system prompt A.
        let first = request_with_tools(
            serde_json::json!([bash_tool(), read_tool()]),
            "You are Claude. Date: 2026-07-01. cwd: /home/a. git: clean.",
            0.0,
        );
        assert!(
            write_tool_definitions_fixture(&fixture, &first).expect("first save"),
            "fixture should be written on first capture"
        );
        assert!(fixture.exists(), "fixture should exist after first capture");
        let recorded = std::fs::read_to_string(&fixture).expect("read fixture");
        let mtime_before = std::fs::metadata(&fixture).unwrap().modified().unwrap();

        // Second capture: DIFFERENT system prompt (date/cwd/git), DIFFERENT
        // sampling params, and the two tools declared in REVERSED order and
        // with their object keys reordered — but the same tool definitions.
        let reordered_bash = serde_json::json!({
            "cache_control": {"type": "ephemeral"},
            "input_schema": {
                "required": ["command"],
                "properties": {
                    "timeout": {"type": "number"},
                    "command": {"description": "the command", "type": "string"}
                },
                "type": "object"
            },
            "description": "Run a shell command",
            "name": "Bash"
        });
        let second = request_with_tools(
            serde_json::json!([read_tool(), reordered_bash]),
            "You are Claude. Date: 2026-12-25. cwd: /tmp/x. git: 3 files changed.",
            0.7,
        );
        assert!(
            !write_tool_definitions_fixture(&fixture, &second).expect("second save"),
            "a volatile-only change must not rewrite the fixture"
        );

        let recorded_after = std::fs::read_to_string(&fixture).expect("re-read fixture");
        assert_eq!(
            recorded, recorded_after,
            "fixture content must be byte-identical after a volatile-only change"
        );
        let mtime_after = std::fs::metadata(&fixture).unwrap().modified().unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "fixture file must not be rewritten when tool definitions are unchanged"
        );
    }

    /// Verifies a change to a tool's name, description, or schema rewrites the
    /// fixture — and that a change to nothing (re-save of the same tools) does
    /// not.
    ///
    /// @tag agent-request-fixtures
    /// @spec specs/Agent-Request-Fixtures.md
    #[test]
    fn test_fixture_refreshes_on_tool_definition_change() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let fixture = dir.path().join("request.json");

        let base = request_with_tools(serde_json::json!([bash_tool()]), "system A", 0.0);
        assert!(
            write_tool_definitions_fixture(&fixture, &base).expect("base save"),
            "first capture must write the fixture"
        );
        let v0 = std::fs::read_to_string(&fixture).expect("read v0");

        // Re-saving the identical tool definition must NOT rewrite.
        assert!(
            !write_tool_definitions_fixture(&fixture, &base).expect("re-save identical"),
            "re-saving identical tool definitions must not rewrite the fixture"
        );
        assert_eq!(
            v0,
            std::fs::read_to_string(&fixture).expect("read v0 again"),
            "fixture bytes must be unchanged after an identical re-save"
        );

        // (1) Name change → rewrite.
        let mut renamed = bash_tool();
        renamed["name"] = serde_json::json!("Shell");
        let req = request_with_tools(serde_json::json!([renamed]), "system A", 0.0);
        assert!(
            write_tool_definitions_fixture(&fixture, &req).expect("name-change save"),
            "a tool NAME change must rewrite the fixture"
        );
        let v_name = std::fs::read_to_string(&fixture).expect("read v_name");
        assert_ne!(v0, v_name, "a tool NAME change must alter fixture content");

        // (2) Description change → rewrite.
        let mut redescribed = bash_tool();
        redescribed["name"] = serde_json::json!("Shell");
        redescribed["description"] = serde_json::json!("Run a shell command (updated)");
        let req = request_with_tools(serde_json::json!([redescribed]), "system A", 0.0);
        assert!(
            write_tool_definitions_fixture(&fixture, &req).expect("desc-change save"),
            "a tool DESCRIPTION change must rewrite the fixture"
        );
        let v_desc = std::fs::read_to_string(&fixture).expect("read v_desc");
        assert_ne!(
            v_name, v_desc,
            "a tool DESCRIPTION change must alter fixture content"
        );

        // (3) Schema change → rewrite.
        let mut reschema = bash_tool();
        reschema["name"] = serde_json::json!("Shell");
        reschema["description"] = serde_json::json!("Run a shell command (updated)");
        reschema["input_schema"]["properties"]["cwd"] = serde_json::json!({"type": "string"});
        let req = request_with_tools(serde_json::json!([reschema]), "system A", 0.0);
        assert!(
            write_tool_definitions_fixture(&fixture, &req).expect("schema-change save"),
            "a tool SCHEMA change must rewrite the fixture"
        );
        let v_schema = std::fs::read_to_string(&fixture).expect("read v_schema");
        assert_ne!(
            v_desc, v_schema,
            "a tool SCHEMA change must alter fixture content"
        );

        // (4) A pure envelope change (system + sampling only) after all the
        // real changes → NO rewrite.
        let envelope_only = request_with_tools(
            {
                let mut t = bash_tool();
                t["name"] = serde_json::json!("Shell");
                t["description"] = serde_json::json!("Run a shell command (updated)");
                t["input_schema"]["properties"]["cwd"] = serde_json::json!({"type": "string"});
                serde_json::json!([t])
            },
            "COMPLETELY DIFFERENT SYSTEM PROMPT",
            0.42,
        );
        assert!(
            !write_tool_definitions_fixture(&fixture, &envelope_only).expect("envelope-only save"),
            "an envelope-only change must NOT rewrite the fixture"
        );
        assert_eq!(
            v_schema,
            std::fs::read_to_string(&fixture).expect("read after envelope-only"),
            "fixture bytes must be unchanged after an envelope-only change"
        );
    }

    #[tokio::test]
    async fn validate_tool_calls_uses_flexible_agent_type_profiles() {
        let mut log = TestLog::new("validate_tool_calls_uses_flexible_agent_type_profiles");
        let player = make_player();
        {
            let mut config = player.config.write().await;
            config.scenario.agent_type = Some("qwen-code".to_string());
            config.scenario.strict_tools_validation = true;
        }

        let tool_calls = vec![serde_json::json!({
            "function": {
                "name": "run_shell_command"
            }
        })];
        let result = player
            .validate_tool_calls_with_strict(
                &tool_calls,
                &serde_json::json!({"messages": []}),
                true,
                &std::collections::HashMap::new(),
            )
            .await;

        let _ = writeln!(log.file, "validation_result={result:?}");
        assert!(
            result.is_ok(),
            "Qwen tool calls should validate through the shared flexible agent parser"
        );
    }

    #[test]
    fn openai_chat_streaming_choices_always_include_finish_reason() {
        let session = make_session(None);
        let response = session
            .generate_streaming_response(
                AggregatedResponse {
                    assistant_text: "Creating the file.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "call_create".to_string(),
                        name: "bash".to_string(),
                        args: HashMap::from([
                            (
                                "command".to_string(),
                                serde_yaml::Value::String("printf hello > test.txt".to_string()),
                            ),
                            (
                                "description".to_string(),
                                serde_yaml::Value::String("Create test.txt".to_string()),
                            ),
                        ]),
                    }],
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::OpenAI,
            )
            .expect("OpenAI Chat stream should be generated");

        let sse_data = response.sse_data.expect("streaming response should include SSE data");
        let mut checked_choices = 0usize;
        for line in sse_data.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let chunk: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            let choices = chunk
                .get("choices")
                .and_then(|choices| choices.as_array())
                .expect("chunk should include choices");
            for choice in choices {
                assert!(
                    choice.as_object().is_some_and(|object| object.contains_key("finish_reason")),
                    "streaming choice must include finish_reason key: {choice}"
                );
                checked_choices += 1;
            }
        }

        assert!(
            checked_choices > 1,
            "test should inspect streaming delta chunks"
        );
    }

    #[test]
    fn anthropic_stop_reason_matches_tool_use_presence() {
        let session = make_session(None);
        fn stream_stop_reason(sse_data: &str) -> Option<String> {
            for line in sse_data.lines().filter_map(|line| line.strip_prefix("data: ")) {
                let event: serde_json::Value = serde_json::from_str(line).ok()?;
                if event.get("type").and_then(|value| value.as_str()) == Some("message_delta") {
                    return event["delta"]["stop_reason"].as_str().map(ToString::to_string);
                }
            }
            None
        }

        let tool_response = session
            .generate_api_response(
                AggregatedResponse {
                    assistant_text: "I will run a command.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "toolu_create".to_string(),
                        name: "Bash".to_string(),
                        args: HashMap::from([(
                            "command".to_string(),
                            serde_yaml::Value::String("printf hello > test.txt".to_string()),
                        )]),
                    }],
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::Anthropic,
            )
            .expect("Anthropic tool-use response should be generated");

        assert_eq!(tool_response.payload["stop_reason"], "tool_use");
        assert!(
            tool_response.payload["content"]
                .as_array()
                .expect("content should be an array")
                .iter()
                .any(|part| part["type"] == "tool_use"),
            "tool response should contain a tool_use block"
        );

        let streaming_tool_response = session
            .generate_streaming_response(
                AggregatedResponse {
                    assistant_text: "I will run a command.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "toolu_create".to_string(),
                        name: "Bash".to_string(),
                        args: HashMap::from([(
                            "command".to_string(),
                            serde_yaml::Value::String("printf hello > test.txt".to_string()),
                        )]),
                    }],
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::Anthropic,
            )
            .expect("Anthropic streaming tool-use response should be generated");
        let tool_sse = streaming_tool_response
            .sse_data
            .expect("streaming response should include SSE data");
        assert_eq!(stream_stop_reason(&tool_sse).as_deref(), Some("tool_use"));
        assert!(
            tool_sse.contains(r#""type":"tool_use""#),
            "streaming tool response should contain a tool_use block"
        );

        let text_response = session
            .generate_api_response(
                AggregatedResponse {
                    assistant_text: "Done.".to_string(),
                    tool_calls: Vec::new(),
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::Anthropic,
            )
            .expect("Anthropic text response should be generated");

        assert_eq!(text_response.payload["stop_reason"], "end_turn");
        assert!(
            text_response.payload["content"]
                .as_array()
                .expect("content should be an array")
                .iter()
                .all(|part| part["type"] != "tool_use"),
            "text response should not contain tool_use blocks"
        );

        let streaming_text_response = session
            .generate_streaming_response(
                AggregatedResponse {
                    assistant_text: "Done.".to_string(),
                    tool_calls: Vec::new(),
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::Anthropic,
            )
            .expect("Anthropic streaming text response should be generated");
        let text_sse = streaming_text_response
            .sse_data
            .expect("streaming response should include SSE data");
        assert_eq!(stream_stop_reason(&text_sse).as_deref(), Some("end_turn"));
        assert!(
            !text_sse.contains(r#""type":"tool_use""#),
            "streaming text response should not contain tool_use blocks"
        );
    }

    #[test]
    fn openai_responses_streaming_text_before_tool_call_is_commentary() {
        let session = make_session(None);
        let response = session
            .generate_streaming_response(
                AggregatedResponse {
                    assistant_text: "I will run a command.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "call_exec".to_string(),
                        name: "exec_command".to_string(),
                        args: HashMap::from([(
                            "cmd".to_string(),
                            serde_yaml::Value::String("printf hello > test.txt".to_string()),
                        )]),
                    }],
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::OpenAIResponses,
            )
            .expect("OpenAI Responses stream should be generated");

        let sse_data = response.sse_data.expect("streaming response should include SSE data");
        assert_openai_responses_sse_done_marker(&sse_data);
        let events = collect_openai_responses_sse_events(&sse_data);
        assert_openai_responses_sse_sequence_numbers(&events);
        assert_openai_responses_sse_grok_required_fields(&events);
        let created_event =
            events.first().expect("Responses stream should start with a created event");
        assert_eq!(
            created_event.get("type").and_then(|value| value.as_str()),
            Some("response.created")
        );
        let created_response = created_event
            .get("response")
            .expect("created event should include response metadata");
        assert!(
            created_response.get("created_at").and_then(|value| value.as_i64()).is_some(),
            "Responses clients require created_at on response.created"
        );
        assert_eq!(
            created_response.get("object").and_then(|value| value.as_str()),
            Some("response"),
            "Grok and other Responses clients require object on response.created"
        );
        assert!(
            created_response
                .get("output")
                .and_then(|value| value.as_array())
                .is_some_and(|output| output.is_empty()),
            "Grok requires output: [] on response.created"
        );
        assert_eq!(
            created_response.get("model").and_then(|value| value.as_str()),
            Some(ah_domain_types::model_defaults::OPENAI)
        );
        let mut saw_commentary_message = false;
        let mut saw_tool_call = false;
        for line in sse_data.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let event: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            if event.get("type").and_then(|value| value.as_str())
                != Some("response.output_item.done")
            {
                continue;
            }
            let item = &event["item"];
            match item.get("type").and_then(|value| value.as_str()) {
                Some("message") => {
                    saw_commentary_message = true;
                    assert_eq!(
                        item.get("phase").and_then(|value| value.as_str()),
                        Some("commentary")
                    );
                }
                Some("function_call") => {
                    saw_tool_call = true;
                    assert_eq!(
                        item.get("name").and_then(|value| value.as_str()),
                        Some("exec_command")
                    );
                    assert_eq!(
                        item.get("call_id").and_then(|value| value.as_str()),
                        Some("call_exec"),
                        "Responses function calls must preserve the agent-facing call_id"
                    );
                    assert!(
                        item.get("id")
                            .and_then(|value| value.as_str())
                            .is_some_and(|id| id.starts_with("fc_")),
                        "Responses function call output item id should use the item id namespace: {item}"
                    );
                    assert_ne!(
                        item.get("id").and_then(|value| value.as_str()),
                        item.get("call_id").and_then(|value| value.as_str()),
                        "Responses function call item id must remain distinct from call_id"
                    );
                }
                _ => {}
            }
            assert!(
                event.get("response_id").and_then(|value| value.as_str()).is_some(),
                "Responses streaming events should include top-level response_id: {event}"
            );
        }

        assert!(
            saw_commentary_message,
            "stream should include assistant commentary before the tool call"
        );
        assert!(
            saw_tool_call,
            "stream should include the tool call after commentary"
        );
        assert!(
            !events.iter().any(|event| {
                event.get("type").and_then(|value| value.as_str()) == Some("response.done")
            }),
            "Responses streams must not include unsupported response.done"
        );
    }

    #[test]
    fn openai_responses_empty_stream_has_no_orphan_output_item_done() {
        let session = make_session(None);
        let response = session
            .generate_streaming_response(
                AggregatedResponse {
                    assistant_text: String::new(),
                    tool_calls: Vec::new(),
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::OpenAIResponses,
            )
            .expect("OpenAI Responses empty stream should be generated");

        let sse_data = response.sse_data.expect("streaming response should include SSE data");
        assert_openai_responses_sse_done_marker(&sse_data);
        let events = collect_openai_responses_sse_events(&sse_data);
        assert_openai_responses_sse_sequence_numbers(&events);
        assert_openai_responses_sse_grok_required_fields(&events);
        let mut saw_output_item_added = false;
        for event in &events {
            match event.get("type").and_then(|value| value.as_str()) {
                Some("response.output_item.added") => saw_output_item_added = true,
                Some("response.output_item.done") => {
                    assert!(
                        saw_output_item_added,
                        "empty Responses stream emitted output_item.done before any output_item.added: {events:#?}"
                    );
                }
                _ => {}
            }
        }

        assert!(
            !events.iter().any(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_item.done")
            }),
            "an empty Responses stream should complete with no output items"
        );
        let completed = events
            .iter()
            .find(|event| {
                event.get("type").and_then(|value| value.as_str()) == Some("response.completed")
            })
            .expect("empty Responses stream should finish with response.completed");
        assert!(
            completed["response"]["output"]
                .as_array()
                .is_some_and(|output| output.is_empty()),
            "empty Responses stream should complete with output: []"
        );
    }

    #[test]
    fn openai_responses_non_streaming_tool_calls_are_top_level_output_items() {
        let mut log =
            TestLog::new("openai_responses_non_streaming_tool_calls_are_top_level_output_items");
        let session = make_session(None);
        let response = session
            .generate_api_response(
                AggregatedResponse {
                    assistant_text: "I will run a command.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "call_exec".to_string(),
                        name: "bash".to_string(),
                        args: HashMap::from([(
                            "command".to_string(),
                            serde_yaml::Value::String("printf hello > test.txt".to_string()),
                        )]),
                    }],
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::OpenAIResponses,
            )
            .expect("OpenAI Responses payload should be generated");

        let _ = writeln!(log.file, "payload={}", response.payload);
        let output = response.payload["output"]
            .as_array()
            .expect("response output should be an array");
        assert_eq!(output.len(), 2, "message and function_call output items");
        assert_eq!(output[0]["type"], "message");
        assert!(
            output[0]["content"]
                .as_array()
                .is_some_and(|content| content.iter().all(|part| part["type"] != "tool_use")),
            "Responses API tool calls must not be nested as message content"
        );
        assert_eq!(output[1]["type"], "function_call");
        assert_eq!(output[1]["call_id"], "call_exec");
        assert_eq!(output[1]["name"], "bash");
        let arguments: serde_json::Value =
            serde_json::from_str(output[1]["arguments"].as_str().expect("arguments string"))
                .expect("function_call arguments should be JSON");
        assert_eq!(arguments["command"], "printf hello > test.txt");
    }

    #[test]
    fn consumed_user_prompt_does_not_replay_first_tool_response() {
        let mut log = TestLog::new("consumed_user_prompt_does_not_replay_first_tool_response");
        let scenario = parse_scenario(
            r#"
name: cursor_replay
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a file named test.txt with content hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll inspect the project first."
  - agentToolUse:
      toolName: listDir
      toolCallId: call_list
      args:
        pattern: "src/**/*.rs"
        path: "."
      result: "src/lib.rs"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Done after the tool result."
"#,
        );
        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Opencode;
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "Create a file named test.txt with content hello"
                    }]
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-replay-cursor".to_string(),
            streaming: false,
        };

        let first = session
            .find_response_for_user_input(
                &scenario,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("first prompt should produce the first tool response");
        let _ = writeln!(log.file, "first_payload={}", first.payload);
        assert_eq!(
            session.current_event_index, 3,
            "cursor should advance past the coalesced tool event"
        );
        assert!(
            serde_json::to_string(&first.payload)
                .expect("serialize first payload")
                .contains("call_list"),
            "first response should include the listDir tool call"
        );

        let replay = session.find_response_for_user_input(
            &scenario,
            &request,
            crate::converters::ApiFormat::OpenAIResponses,
            false,
        );
        assert!(
            replay.is_err(),
            "consumed userInputs must not be matched again from the start of the timeline"
        );

        let follow_up = session
            .find_next_sequential_response(
                &scenario,
                None,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("sequential fallback should continue after the consumed tool");
        let follow_up_payload =
            serde_json::to_string(&follow_up.payload).expect("serialize follow-up payload");
        let _ = writeln!(log.file, "follow_up_payload={follow_up_payload}");
        assert!(
            follow_up_payload.contains("Done after the tool result"),
            "follow-up should advance to the next model response"
        );
        assert!(
            !follow_up_payload.contains("call_list"),
            "follow-up must not replay the already emitted tool call"
        );
    }

    #[tokio::test]
    async fn session_boundary_meaningful_first_prompt_starts_playback() {
        let mut log = TestLog::new("session_boundary_meaningful_first_prompt_starts_playback");
        let scenario = parse_scenario(
            r#"
name: session_boundary_prompt
timeline:
  - sessionStart:
      sessionId: resumed-session
  - userInputs:
      - relativeTime: 0
        input: "Continue the loaded work"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Continuing the loaded work now."
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Opencode,
            "unknown".to_string(),
            None,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "Continue the loaded work"
                    }]
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-session-boundary-prompt".to_string(),
            streaming: false,
        };

        let response = session
            .process_request(&request, &scenario)
            .await
            .expect("meaningful first prompt should play the scenario");
        let payload = serde_json::to_string(&response.payload).expect("serialize payload");
        let _ = writeln!(log.file, "payload={payload}");
        assert!(
            payload.contains("Continuing the loaded work now"),
            "meaningful first prompt should not receive the synthetic load-session response"
        );
        assert!(
            !payload.contains("Session loaded successfully"),
            "synthetic load-session response is only for explicit non-meaningful load requests"
        );
        assert!(session.scenario_started);
        assert!(!session.session_loaded);
    }

    #[tokio::test]
    async fn opencode_title_utility_request_does_not_start_or_consume_scenario() {
        let mut log =
            TestLog::new("opencode_title_utility_request_does_not_start_or_consume_scenario");
        let scenario = parse_scenario(
            r#"
name: opencode_title_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a Button component in React"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I will create a Button component for you."
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Opencode,
            "unknown".to_string(),
            None,
        );
        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "user",
                        "content": "Generate a title for this conversation:\n"
                    },
                    {
                        "role": "user",
                        "content": "Create a Button component in React"
                    }
                ],
                "stream": true
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-opencode-title-utility".to_string(),
            streaming: true,
        };

        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("title utility request should receive a synthetic response");
        let sse = title_response.sse_data.expect("streaming utility response should be SSE");
        let _ = writeln!(log.file, "title_sse={sse}");
        assert_eq!(
            collect_openai_chat_sse_text(&sse),
            "Test session",
            "title utility response should be deterministic non-scenario text"
        );
        assert_eq!(
            session.current_event_index, 0,
            "title request must not consume scenario events"
        );
        assert!(
            !session.scenario_started,
            "title request must not start scenario playback"
        );
        assert_eq!(
            session.requests_served, 0,
            "utility requests should not count toward loop detection"
        );

        let prompt_request = openai_chat_user_request("Create a Button component in React", false);
        let prompt_response = session
            .process_request(&prompt_request, &scenario)
            .await
            .expect("real prompt should receive scripted scenario response");
        let content = prompt_response.payload["choices"][0]["message"]["content"]
            .as_str()
            .expect("scripted response content");
        assert_eq!(content, "I will create a Button component for you.");
        assert!(session.scenario_started);
    }

    #[tokio::test]
    async fn goose_short_title_utility_request_preserves_first_tool_response() {
        let mut log =
            TestLog::new("goose_short_title_utility_request_preserves_first_tool_response");
        let scenario = parse_scenario(
            r#"
name: goose_title_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a file named test.txt with content hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll create the file."
  - agentToolUse:
      toolName: runCmd
      toolCallId: goose-shell-write-test
      args:
        cmd: 'printf "%s\n" "hello" > test.txt'
      result: "Created test.txt"
      status: ok
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Goose,
            "unknown".to_string(),
            None,
        );
        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "system",
                        "content": "Generate a short title (four words or less) that describes the topic of the user's messages. Reply with only the title, nothing else."
                    },
                    {
                        "role": "user",
                        "content": "---BEGIN USER MESSAGES---\nCreate a file named test.txt with content hello\n---END USER MESSAGES---\n\nGenerate a short title for the above messages."
                    }
                ],
                "stream": true,
                "stream_options": {"include_usage": true}
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-goose-title-utility".to_string(),
            streaming: true,
        };

        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("Goose title utility request should receive a synthetic response");
        let title_sse =
            title_response.sse_data.expect("streaming title response should include SSE");
        let _ = writeln!(log.file, "title_sse={title_sse}");
        assert_eq!(collect_openai_chat_sse_text(&title_sse), "Test session");
        assert_eq!(
            session.current_event_index, 0,
            "title request must not consume the pending Goose tool response"
        );
        assert!(!session.scenario_started);
        assert_eq!(session.requests_served, 0);

        let prompt_response = session
            .process_request(
                &openai_chat_user_request("Create a file named test.txt with content hello", false),
                &scenario,
            )
            .await
            .expect("real Goose prompt should receive the scripted tool response");
        let _ = writeln!(log.file, "prompt_payload={}", prompt_response.payload);
        let tool_calls = prompt_response.payload["choices"][0]["message"]["tool_calls"]
            .as_array()
            .expect("Goose scripted response should include tool calls");
        assert_eq!(tool_calls[0]["function"]["name"], "developer__shell");
        assert_eq!(
            session.current_event_index, 3,
            "real prompt should consume the user input plus following tool action"
        );
        assert!(session.scenario_started);
    }

    #[tokio::test]
    async fn opencode_developer_title_utility_request_preserves_first_scripted_response() {
        let mut log = TestLog::new(
            "opencode_developer_title_utility_request_preserves_first_scripted_response",
        );
        let scenario = parse_scenario(
            r#"
name: opencode_developer_title_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a Button component in React"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I will create a Button component for you."
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Opencode,
            "unknown".to_string(),
            None,
        );
        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {
                        "type": "message",
                        "role": "developer",
                        "content": [{
                            "type": "input_text",
                            "text": "Generate a title for this conversation. Return only the title."
                        }]
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": "Create a Button component in React"
                        }]
                    }
                ],
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-opencode-developer-title-utility".to_string(),
            streaming: false,
        };

        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("developer title utility request should receive a synthetic response");
        let _ = writeln!(log.file, "title_payload={}", title_response.payload);
        assert_eq!(
            title_response.payload["output"][0]["content"][0]["text"],
            "Test session"
        );
        assert_eq!(session.current_event_index, 0);
        assert!(!session.scenario_started);
        assert!(!session.session_loaded);
        assert_eq!(session.requests_served, 0);

        let prompt_response = session
            .process_request(
                &openai_chat_user_request("Create a Button component in React", false),
                &scenario,
            )
            .await
            .expect("real prompt should still receive first scenario response");
        assert_eq!(
            prompt_response.payload["choices"][0]["message"]["content"],
            "I will create a Button component for you."
        );
        assert!(session.scenario_started);
    }

    #[tokio::test]
    async fn claude_2_1_272_naming_session_title_preserves_first_scripted_response() {
        let mut log =
            TestLog::new("claude_2_1_272_naming_session_title_preserves_first_scripted_response");
        let scenario = parse_scenario(
            r#"
name: claude_2_1_272_naming_session_title
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Add offline-first sync to the task manager'
  - llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'The offline-first milestone plan.'
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            "2.1.272".to_string(),
            None,
        );
        // The observed Claude Code 2.1.272 eager session-titling call: a
        // `<session>`-wrapped copy of the real prompt plus the "naming a
        // coding session" system instruction. It must receive the synthetic
        // title — not the scenario's first scripted turn.
        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "<session>\nAdd offline-first sync to the task manager\n</session>"
                    }]
                }],
                "system": [
                    {
                        "type": "text",
                        "text": "x-anthropic-billing-header: cc_version=2.1.272.5ba; cc_entrypoint=sdk-cli;"
                    },
                    {
                        "type": "text",
                        "text": "You are a Claude agent, built on Anthropic's Claude Agent SDK."
                    },
                    {
                        "type": "text",
                        "text": "You are naming a coding session so the user can pick it out of a long list of sessions. The title is a name for what the session is about, not a sentence describing the task: a short noun phrase of two to five words, in sentence case."
                    }
                ],
                "tools": [],
                "stream": true
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-claude-2.1.272-title".to_string(),
            streaming: true,
        };

        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("2.1.272 titling call should receive a synthetic response");
        let title_sse =
            title_response.sse_data.expect("streaming title response should include SSE");
        let _ = writeln!(log.file, "title_sse={title_sse}");
        assert_eq!(
            collect_anthropic_sse_text(&title_sse),
            r#"{"title":"Test session"}"#
        );
        assert_eq!(
            session.current_event_index, 0,
            "titling call must not consume scenario events"
        );
        assert!(
            !session.scenario_started,
            "titling call must not start scenario playback"
        );
        assert_eq!(
            session.requests_served, 0,
            "utility requests should not count toward loop detection"
        );

        // The real planning turn that follows must still receive the first
        // scripted response — not "scenario exhausted".
        let prompt_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": "Add offline-first sync to the task manager"
                }],
                "system": [{
                    "type": "text",
                    "text": "You are a Claude agent, built on Anthropic's Claude Agent SDK."
                }]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-claude-2.1.272-real-prompt".to_string(),
            streaming: false,
        };

        let prompt_response = session
            .process_request(&prompt_request, &scenario)
            .await
            .expect("real prompt should receive the first scripted response");
        let payload = serde_json::to_value(&prompt_response.payload).expect("payload to JSON");
        let _ = writeln!(log.file, "prompt_payload={payload}");
        let texts = payload["content"]
            .as_array()
            .expect("Anthropic response content should be an array")
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            texts.contains("The offline-first milestone plan."),
            "real prompt must receive the scripted plan, got: {texts}"
        );
        assert!(session.scenario_started);
        assert_eq!(session.requests_served, 1);
    }

    /// Codex's titling instruction, verbatim from the 0.154.0 wire capture
    /// (`live-codex-current-rollout-captured-in-ahr-2691064-*.log`). The
    /// wrapper embeds the user prompt UNCHANGED, which is exactly why
    /// `user_input_text_matches`' `contains` lets it consume the scripted
    /// answer.
    fn codex_task_title_instruction(wrapper: &str, prompt: &str) -> String {
        format!(
            "Generate a concise, single-line task title of at most 36 characters and under five \
             words where possible. Start with an imperative verb. Capitalize only the first word \
             unless the user's language, proper nouns, acronyms, or code terms require otherwise. \
             Preserve ticket references exactly. Write in the user's language. Do not use quotes, \
             markdown, or trailing punctuation. Do not answer the request.\n\n{wrapper}\n{prompt}"
        )
    }

    /// The `text.format` block Codex pins on its title call: a strict
    /// `json_schema` with a single required `title` property.
    fn codex_title_output_format() -> serde_json::Value {
        serde_json::json!({
            "verbosity": "low",
            "format": {
                "type": "json_schema",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": {
                        "title": {"type": "string", "minLength": 1, "maxLength": 36}
                    },
                    "required": ["title"],
                    "additionalProperties": false
                },
                "name": "codex_output_schema"
            }
        })
    }

    /// A tool-less Codex title request for `prompt`, wrapped by `wrapper`.
    fn codex_title_request(request_id: &str, wrapper: &str, prompt: &str) -> ProxyRequest {
        ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "gpt-5.2-codex",
                "instructions": "You are GPT-5.2 running in the Codex CLI, a terminal-based \
                                 coding assistant.",
                "input": [
                    {
                        "type": "message",
                        "role": "developer",
                        "content": [{
                            "type": "input_text",
                            "text": "<permissions instructions>\nApproval policy is currently \
                                     never.\n</permissions instructions>"
                        }]
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": codex_task_title_instruction(wrapper, prompt)
                        }]
                    }
                ],
                "tools": [],
                "tool_choice": "auto",
                "stream": true,
                "text": codex_title_output_format()
            }),
            headers: std::collections::HashMap::new(),
            request_id: request_id.to_string(),
            streaming: true,
        }
    }

    /// The 10-tool catalog Codex 0.154.0 declares on a real turn. Only the
    /// names matter to the proxy's reconciliation.
    fn codex_0_154_tools() -> serde_json::Value {
        serde_json::json!([
            {"type": "function", "name": "exec_command"},
            {"type": "function", "name": "write_stdin"},
            {"type": "function", "name": "apply_patch"},
            {"type": "function", "name": "update_plan"},
            {"type": "function", "name": "view_image"},
            {"type": "function", "name": "request_user_input"}
        ])
    }

    /// Codex 0.154.0 issues its task-title request CONCURRENTLY with the real
    /// turn, so under load the title can reach the player FIRST. Because the
    /// title wrapper embeds the user prompt verbatim and
    /// `user_input_text_matches` matches with `contains`, the title request
    /// used to be served the scripted answer; the real turn then found the
    /// script exhausted and Codex reported `task_complete
    /// last_agent_message: null`. Process the title first here — the losing
    /// order — and require the answer to survive for the real turn.
    #[tokio::test]
    async fn codex_0_154_task_title_before_turn_preserves_scripted_answer() {
        let mut log = TestLog::new("codex_0_154_task_title_before_turn_preserves_scripted_answer");
        let scenario = parse_scenario(
            r#"
name: codex_task_title_race
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'What is 2+2?'
  - llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'The answer is 4.'
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "0.154.0".to_string(),
            None,
        );

        let title_request =
            codex_title_request("test-codex-title-first", "User prompt:", "What is 2+2?");
        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("the task-title call should receive a synthetic response");
        let title_sse = title_response.sse_data.expect("streaming title response should be SSE");
        log.record("title_sse", &title_sse);
        assert_eq!(
            collect_openai_responses_sse_text(&title_sse),
            r#"{"title":"Test session"}"#,
            "the strict json_schema demands a JSON object, not bare prose"
        );
        assert_eq!(
            session.current_event_index, 0,
            "the title call must not consume scenario events"
        );
        assert!(
            !session.scenario_started,
            "the title call must not start scenario playback"
        );
        assert_eq!(
            session.requests_served, 0,
            "utility requests must not count toward loop detection"
        );

        let turn_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "gpt-5.2-codex",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "What is 2+2?"}]
                }],
                "tools": codex_0_154_tools(),
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-codex-real-turn".to_string(),
            streaming: false,
        };
        let turn_response = session
            .process_request(&turn_request, &scenario)
            .await
            .expect("the real turn should receive the scripted answer");
        let payload = serde_json::to_string(&turn_response.payload).expect("serialize turn");
        log.record("turn_payload", &payload);
        assert!(
            payload.contains("The answer is 4."),
            "the real turn must still receive the scripted answer, got: {payload}"
        );
        assert!(session.scenario_started);
    }

    /// The #6 shape: the title request arrives while the scripted question is
    /// parked awaiting the human answer. Previously it was handed the
    /// post-answer turn through `find_next_sequential_response`, so when the
    /// answer finally arrived the cursor had already moved past the
    /// continuation and the `runCmd` was lost (`notes.md` never changed).
    #[tokio::test]
    async fn codex_task_title_while_question_parked_preserves_post_answer_turn() {
        let mut log =
            TestLog::new("codex_task_title_while_question_parked_preserves_post_answer_turn");
        let yaml = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/scenarios/e2e/native_tui_request_user_input.yaml"),
        )
        .expect("read native_tui_request_user_input.yaml");
        let scenario = parse_scenario(&yaml);
        let prompt = "Add authentication to the API — pick the approach you think is best and \
                      ask me if unsure";

        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "0.154.0".to_string(),
            None,
        );

        // 1. The real turn: Codex declares its catalog and gets the scripted
        //    `request_user_input` question.
        let turn_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "gpt-5.2-codex",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": prompt}]
                }],
                "tools": codex_0_154_tools(),
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-codex-question-turn".to_string(),
            streaming: false,
        };
        let question_response = session
            .process_request(&turn_request, &scenario)
            .await
            .expect("the real turn should receive the scripted question");
        let question_payload =
            serde_json::to_string(&question_response.payload).expect("serialize question");
        log.record("question_payload", &question_payload);
        assert!(
            question_payload.contains("request_user_input"),
            "the real turn must receive the scripted question, got: {question_payload}"
        );

        // 2. The title request lands while the question is parked.
        let title_request = codex_title_request("test-codex-title-parked", "User prompt:", prompt);
        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("the task-title call should receive a synthetic response");
        let title_sse = title_response.sse_data.expect("streaming title response should be SSE");
        log.record("title_sse", &title_sse);
        assert_eq!(
            collect_openai_responses_sse_text(&title_sse),
            r#"{"title":"Test session"}"#
        );

        // 3. The human answer arrives as the question tool's output. The
        //    post-answer continuation must still be there.
        let answer_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "gpt-5.2-codex",
                "input": [{
                    "type": "function_call_output",
                    "call_id": "auth_method",
                    "output": "{\"auth_method\":\"jwt\"}"
                }],
                "tools": codex_0_154_tools(),
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-codex-answer".to_string(),
            streaming: false,
        };
        let continuation = session
            .process_request(&answer_request, &scenario)
            .await
            .expect("the answered question should receive the post-answer continuation");
        let continuation_payload =
            serde_json::to_string(&continuation.payload).expect("serialize continuation");
        log.record("continuation_payload", &continuation_payload);
        assert!(
            continuation_payload.contains("exec_command"),
            "the post-answer runCmd must be served as Codex's declared `exec_command` alias, \
             got: {continuation_payload}"
        );
        assert!(
            continuation_payload.contains("Implementing JWT authentication"),
            "the post-answer runCmd must carry the scripted command, got: \
             {continuation_payload}"
        );
    }

    /// The 0.154.0 binary carries a SECOND title template, used when Codex
    /// re-titles an ongoing thread: the same "single-line task title"
    /// instruction, but wrapped with "Prioritize the current task and latest
    /// substantive user request.\n\nRecent conversation messages:" instead of
    /// "User prompt:". It is the same self-titling call and must classify the
    /// same way.
    #[tokio::test]
    async fn codex_retitle_recent_messages_is_utility() {
        let mut log = TestLog::new("codex_retitle_recent_messages_is_utility");
        let scenario = parse_scenario(
            r#"
name: codex_retitle
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'What is 2+2?'
  - llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'The answer is 4.'
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "0.154.0".to_string(),
            None,
        );

        let retitle = codex_title_request(
            "test-codex-retitle",
            "Prioritize the current task and latest substantive user request.\n\nRecent \
             conversation messages:",
            "user: What is 2+2?\nassistant: The answer is 4.",
        );
        let response = session
            .process_request(&retitle, &scenario)
            .await
            .expect("the re-title call should receive a synthetic response");
        let sse = response.sse_data.expect("streaming re-title response should be SSE");
        log.record("retitle_sse", &sse);
        assert_eq!(
            collect_openai_responses_sse_text(&sse),
            r#"{"title":"Test session"}"#
        );
        assert_eq!(session.current_event_index, 0);
        assert!(!session.scenario_started);
    }

    /// Each of the three signals is load-bearing on its own.
    #[test]
    fn is_codex_task_title_request_requires_all_three_signals() {
        let mut log = TestLog::new("is_codex_task_title_request_requires_all_three_signals");
        let title_payload = codex_title_request("sig", "User prompt:", "What is 2+2?").payload;
        log.record("title_payload", &title_payload);
        assert!(
            ScenarioSession::is_codex_task_title_request(&title_payload),
            "the captured 0.154.0 title request must match"
        );

        // 1. A tool surface means a real turn, whatever else it carries.
        let mut with_tools = title_payload.clone();
        with_tools["tools"] = codex_0_154_tools();
        assert!(
            !ScenarioSession::is_codex_task_title_request(&with_tools),
            "a request that declares tools is a real turn"
        );

        // 2. A different structured-output schema is the scenario's own, not a
        //    title. `codex_output_schema` is the name Codex stamps on EVERY
        //    `--output-schema` call, so the name must not be the signal.
        let mut answer_schema = title_payload.clone();
        answer_schema["text"]["format"]["schema"] = serde_json::json!({
            "type": "object",
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"],
            "additionalProperties": false
        });
        assert!(
            !ScenarioSession::is_codex_task_title_request(&answer_schema),
            "a scenario's own `codex_output_schema` call must not be swallowed"
        );
        let mut extra_property = title_payload.clone();
        extra_property["text"]["format"]["schema"]["properties"]["summary"] =
            serde_json::json!({"type": "string"});
        assert!(
            !ScenarioSession::is_codex_task_title_request(&extra_property),
            "a schema with more than `title` is not the title call"
        );
        let mut no_format = title_payload.clone();
        no_format.as_object_mut().expect("payload object").remove("text");
        assert!(
            !ScenarioSession::is_codex_task_title_request(&no_format),
            "a request with no structured output is not the title call"
        );

        // 3. The title schema alone is not proof: a scenario may legitimately
        //    ask for a `{title}` object. Codex's own titling instruction is
        //    what identifies the agent titling ITSELF.
        let plain_prompt = codex_title_request("sig", "User prompt:", "What is 2+2?").payload;
        let mut without_instruction = plain_prompt;
        without_instruction["input"][1]["content"][0]["text"] =
            serde_json::json!("Give me a title for this release: v2.0");
        assert!(
            !ScenarioSession::is_codex_task_title_request(&without_instruction),
            "without Codex's titling instruction this is a scenario turn"
        );
        let mut wrong_wrapper = codex_title_request("sig", "Context:", "What is 2+2?").payload;
        wrong_wrapper["request_id"] = serde_json::json!("sig");
        assert!(
            !ScenarioSession::is_codex_task_title_request(&wrong_wrapper),
            "the instruction without either known wrapper is not evidence of self-titling"
        );
    }

    /// goose 1.50.1's session-title instruction, verbatim from the wire capture
    /// (`live-goose-direct-pty-send-prompt-projects-events-1577725-*.log`,
    /// request `req-9ca76bb4`). Trimmed to the rule paragraph the classifier
    /// reads; the examples that follow carry no signal.
    const GOOSE_1_50_1_TITLE_SYSTEM: &str = concat!(
        "Generate a short title (four words or less) for this conversation.\n\n",
        "Title what the work is ABOUT, not the mechanical activity. Many conversations share ",
        "the same workflow steps (creating a PR, setting up a worktree, drafting an email, ",
        "summarizing a document); a good title carries the distinguishing subject instead — ",
        "a ticket or issue ID, feature name, customer or company, person, document, event, or ",
        "project.\n\nReply with only the title, nothing else. Do not show your reasoning.",
    );

    /// goose wraps the conversation it is titling in its own markers, the way
    /// Claude wraps it in `<session>`.
    const GOOSE_1_50_1_TITLE_USER: &str = concat!(
        "---BEGIN HINTS (optional signals like the working folder; use them only when they ",
        "match the subject of the messages)---\nworking folder: .tmp9R7CHe\n---END HINTS---\n\n",
        "---BEGIN USER MESSAGES---\nWhat is 2+2?\n---END USER MESSAGES---\n\n",
        "Generate a short title for the above messages.",
    );

    /// goose 1.50.1 opens every session with a title request on the SAME chat
    /// endpoint as the real turn, with no tools and the user prompt embedded
    /// verbatim between its `---BEGIN USER MESSAGES---` markers. Answering it
    /// from the timeline consumed the only scripted turn; the real turn then
    /// received an empty response, goose persisted "The model returned an empty
    /// response. Please resend your message to continue." and retried four
    /// times, and the session watcher projected that placeholder instead of the
    /// scripted answer.
    #[tokio::test]
    async fn goose_1_50_1_session_title_preserves_first_scripted_response() {
        let mut log = TestLog::new("goose_1_50_1_session_title_preserves_first_scripted_response");
        let scenario = parse_scenario(
            r#"
name: goose_session_title
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'What is 2+2?'
  - llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'The answer is 4.'
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Goose,
            "1.50.1".to_string(),
            None,
        );

        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "gpt-4o",
                "messages": [
                    {"role": "system", "content": GOOSE_1_50_1_TITLE_SYSTEM},
                    {"role": "user", "content": GOOSE_1_50_1_TITLE_USER}
                ],
                "max_tokens": 16384,
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-goose-title".to_string(),
            streaming: false,
        };
        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("the session-title call should receive a synthetic response");
        let title_payload = serde_json::to_string(&title_response.payload).expect("serialize");
        log.record("title_payload", &title_payload);
        assert!(
            title_payload.contains("Test session"),
            "the title call must receive the synthetic title, got: {title_payload}"
        );
        assert_eq!(
            session.current_event_index, 0,
            "the title call must not consume scenario events"
        );
        assert!(!session.scenario_started);
        assert_eq!(session.requests_served, 0);

        // The real turn carries goose's `<turn-context>` envelope appended to
        // the prompt inside the SAME user message; `contains` matching already
        // handles that, and the scripted answer must still be there.
        let turn_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "gpt-4o",
                "messages": [
                    {
                        "role": "system",
                        "content": "You are a general-purpose AI agent called goose, created \
                                    by AAIF (Agentic AI Foundation)."
                    },
                    {
                        "role": "user",
                        "content": "What is 2+2?\n<turn-context>\n\
                                    <current-time>2026-10-02 07:05:00 +03:00</current-time>\n\
                                    <working-directory>/workspace</working-directory>\n\
                                    </turn-context>"
                    }
                ],
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-goose-turn".to_string(),
            streaming: false,
        };
        let turn_response = session
            .process_request(&turn_request, &scenario)
            .await
            .expect("the real turn should receive the scripted answer");
        let turn_payload = serde_json::to_string(&turn_response.payload).expect("serialize");
        log.record("turn_payload", &turn_payload);
        assert!(
            turn_payload.contains("The answer is 4."),
            "the real turn must still receive the scripted answer, got: {turn_payload}"
        );
        assert!(session.scenario_started);
    }

    /// Each of the three literals is load-bearing, so a scenario that merely
    /// talks about titles is not swallowed.
    #[test]
    fn goose_title_instruction_requires_all_three_literals() {
        let classify = ScenarioSession::classify_utility_instruction_text;
        assert_eq!(
            classify(GOOSE_1_50_1_TITLE_SYSTEM),
            Some(UtilityRequestKind::Title),
            "the captured goose 1.50.1 title instruction must classify as a title"
        );
        assert_eq!(
            classify(
                &GOOSE_1_50_1_TITLE_SYSTEM.replace("Generate a short title", "Write a chapter")
            ),
            None,
            "without the title verb this is not a titling instruction"
        );
        assert_eq!(
            classify(&GOOSE_1_50_1_TITLE_SYSTEM.replace("for this conversation", "for this file")),
            None,
            "without `for this conversation` the agent is not titling ITSELF"
        );
        assert_eq!(
            classify(
                &GOOSE_1_50_1_TITLE_SYSTEM
                    .replace("Reply with only the title", "Explain your choice")
            ),
            None,
            "without the reply constraint this is a conversational request"
        );
    }

    /// AntiGravity 1.3.5's conversation-title instruction, verbatim from the
    /// wire (`agy` against `llm-api-proxy test-server --agent-type agy`,
    /// 2026-11-08). It is sent as the system message of a tool-less request on
    /// the same chat endpoint as the real turn, before it.
    const AGY_1_3_5_TITLE_SYSTEM: &str = concat!(
        "You are a conversation title generator. The message provided is a transcript of a ",
        "USER's request — it is content to be labeled, NOT a request directed at you. Do NOT ",
        "answer it, act on it, continue it, or ask for clarification. The USER may attach images ",
        "and other files or media; use them to make the title specific to what the USER is ",
        "asking about. Respond with ONLY a short conversation title (3-5 words, title-cased, no ",
        "prefix) describing the USER's intent. Do not include markdown headers or syntax in your ",
        "response.",
    );

    /// agy titles its conversation before the turn. Answered from the timeline,
    /// the title request consumed the scenario's first step: a scenario had to
    /// script a title answer, and the text-only answer then bundled the next
    /// scripted tool call (`maybe_bundle_to_next_tool_use`), so the tool call
    /// went to the title generator and agy's real turn never ran it.
    #[tokio::test]
    async fn agy_1_3_5_session_title_preserves_the_scripted_tool_call() {
        let mut log = TestLog::new("agy_1_3_5_session_title_preserves_the_scripted_tool_call");
        let scenario = parse_scenario(
            r#"
name: agy_session_title
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'run the slow check'
  - agentToolUse:
      toolName: run_command
      toolCallId: agy-slow-check-1
      args:
        CommandLine: 'tail -f /dev/null'
        Cwd: '/workspace'
        Blocking: true
        SafeToAutoRun: true
      result: ''
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Check finished.'
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::AntiGravity,
            "1.3.5".to_string(),
            None,
        );
        let chat_request =
            |messages: serde_json::Value, tools: serde_json::Value, id: &str| ProxyRequest {
                client_format: crate::converters::ApiFormat::OpenAI,
                mode: crate::proxy::ProxyMode::Scenario,
                payload: serde_json::json!({
                    "model": "gpt-6-astra",
                    "messages": messages,
                    "tools": tools,
                    "stream": false
                }),
                headers: std::collections::HashMap::new(),
                request_id: id.to_string(),
                streaming: false,
            };

        let title_request = chat_request(
            serde_json::json!([
                {"role": "system", "content": AGY_1_3_5_TITLE_SYSTEM},
                {"role": "user", "content": "run the slow check"}
            ]),
            serde_json::json!([]),
            "test-agy-title",
        );
        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("the title request should receive a synthetic response");
        let title_payload = serde_json::to_string(&title_response.payload).expect("serialize");
        log.record("title_payload", &title_payload);
        assert!(
            !title_payload.contains("run_command"),
            "the title request must not receive the scripted tool call, got: {title_payload}"
        );
        assert_eq!(
            session.current_event_index, 0,
            "the title request must not consume scenario events"
        );
        assert!(!session.scenario_started);

        let turn_request = chat_request(
            serde_json::json!([
                {"role": "system", "content": "You are Antigravity, a coding agent."},
                {"role": "user", "content": "run the slow check"}
            ]),
            serde_json::json!([{
                "type": "function",
                "function": {
                    "name": "run_command",
                    "description": "Run a shell command",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "CommandLine": {"type": "string"},
                            "Cwd": {"type": "string"}
                        }
                    }
                }
            }]),
            "test-agy-turn",
        );
        let turn_response = session
            .process_request(&turn_request, &scenario)
            .await
            .expect("the real turn should receive the scripted tool call");
        let turn_payload = serde_json::to_string(&turn_response.payload).expect("serialize");
        log.record("turn_payload", &turn_payload);
        assert!(
            turn_payload.contains("run_command") && turn_payload.contains("tail -f /dev/null"),
            "the real turn must receive the scripted run_command call, got: {turn_payload}"
        );
        assert!(session.scenario_started);
    }

    #[test]
    fn agy_title_instruction_classifies_as_a_title() {
        assert_eq!(
            ScenarioSession::classify_utility_instruction_text(AGY_1_3_5_TITLE_SYSTEM),
            Some(UtilityRequestKind::Title),
            "the captured agy 1.3.5 title instruction must classify as a title"
        );
        assert_eq!(
            ScenarioSession::classify_utility_instruction_text(
                "You are a test generator. Write a unit test for the conversation parser."
            ),
            None,
            "a prompt that names a generator without asking for a title is not utility traffic"
        );
    }

    #[tokio::test]
    async fn claude_title_utility_request_preserves_first_tool_response() {
        let mut log = TestLog::new("claude_title_utility_request_preserves_first_tool_response");
        let scenario = parse_scenario(
            r#"
name: claude_title_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Create a file called test.txt with the content "Hello World"'
  - agentToolUse:
      toolName: writeFile
      toolCallId: write-test-1
      args:
        file_path: test.txt
        content: Hello World
      result: File written successfully
      status: ok
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            "unknown".to_string(),
            None,
        );
        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "Create a file called test.txt with the content \"Hello World\""
                    }]
                }],
                "system": [
                    {
                        "type": "text",
                        "text": "x-anthropic-billing-header: cc_version=2.1.220.25c; cc_entrypoint=cli;"
                    },
                    {
                        "type": "text",
                        "text": "You are Claude Code, Anthropic's official CLI for Claude."
                    },
                    {
                        "type": "text",
                        "text": "Generate a concise, sentence-case title (3-7 words) that captures the main topic or goal of this coding session. Return JSON with a single \"title\" field."
                    }
                ],
                "tools": [],
                "stream": true
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-claude-title-utility".to_string(),
            streaming: true,
        };

        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("Claude title utility request should receive a synthetic response");
        let title_sse =
            title_response.sse_data.expect("streaming title response should include SSE");
        let _ = writeln!(log.file, "title_sse={title_sse}");
        assert_eq!(
            collect_anthropic_sse_text(&title_sse),
            r#"{"title":"Test session"}"#
        );
        assert_eq!(
            session.current_event_index, 0,
            "title request must not consume scenario events"
        );
        assert!(
            !session.scenario_started,
            "title request must not start scenario playback"
        );
        assert_eq!(
            session.requests_served, 0,
            "utility requests should not count toward loop detection"
        );

        let prompt_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "Create a file called test.txt with the content \"Hello World\""
                    }]
                }],
                "system": [{
                    "type": "text",
                    "text": "You are a Claude agent, built on Anthropic's Claude Agent SDK."
                }],
                "tools": [{
                    "name": "Write",
                    "description": "Write a file",
                    "input_schema": {
                        "type": "object",
                        "properties": {
                            "file_path": { "type": "string" },
                            "content": { "type": "string" }
                        },
                        "required": ["file_path", "content"]
                    }
                }],
                "stream": true
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-claude-real-prompt".to_string(),
            streaming: true,
        };

        let prompt_response = session
            .process_request(&prompt_request, &scenario)
            .await
            .expect("real Claude prompt should receive first scripted tool response");
        let prompt_sse =
            prompt_response.sse_data.expect("streaming tool response should include SSE");
        let _ = writeln!(log.file, "prompt_sse={prompt_sse}");
        assert!(
            prompt_sse.contains(r#""type":"tool_use""#),
            "real prompt should receive an Anthropic tool_use block: {prompt_sse}"
        );
        assert!(
            prompt_sse.contains(r#""name":"Write""#),
            "scenario writeFile tool should map to Claude Write: {prompt_sse}"
        );
        assert_eq!(
            anthropic_stream_stop_reason(&prompt_sse).as_deref(),
            Some("tool_use")
        );
        assert!(session.scenario_started);
    }

    /// Claude Code 2.1.220 concurrently requests a session title and its first
    /// model turn. The title request must remain out-of-band, while the first
    /// real turn must retain the scenario's blocking question. This exact
    /// ordering caught both stale version capability data and accidental
    /// scenario-cursor consumption by utility requests.
    #[tokio::test]
    async fn claude_2_1_220_title_then_prompt_serves_ask_user_question() {
        let mut log = TestLog::new("claude_2_1_220_title_then_prompt_serves_ask_user_question");
        let yaml = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/scenarios/e2e/native_tui_ask_user_question.yaml"),
        )
        .expect("read native_tui_ask_user_question.yaml");
        let scenario = parse_scenario(&yaml);
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            "2.1.220".to_string(),
            None,
        );

        let title_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "<session>Add authentication to the API</session>"
                    }]
                }],
                "system": [
                    {
                        "type": "text",
                        "text": "x-anthropic-billing-header: cc_version=2.1.220.25c; cc_entrypoint=cli;"
                    },
                    {
                        "type": "text",
                        "text": "You are Claude Code, Anthropic's official CLI for Claude."
                    },
                    {
                        "type": "text",
                        "text": "Generate a concise, sentence-case title (3-7 words). Return JSON with a single \"title\" field."
                    }
                ],
                "tools": [],
                "stream": true
            }),
            headers: std::collections::HashMap::new(),
            request_id: "claude-2.1.220-title".to_string(),
            streaming: true,
        };

        let title_response = session
            .process_request(&title_request, &scenario)
            .await
            .expect("title request should receive a synthetic response");
        let title_sse =
            title_response.sse_data.expect("streaming title response should include SSE");
        let _ = writeln!(log.file, "title_sse={title_sse}");
        assert_eq!(
            collect_anthropic_sse_text(&title_sse),
            r#"{"title":"Test session"}"#
        );
        assert_eq!(session.current_event_index, 0);
        assert!(!session.scenario_started);
        assert_eq!(session.requests_served, 0);

        let prompt_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": "Add authentication to the API — pick the approach you think is best and ask me if unsure"
                }],
                "system": [{
                    "type": "text",
                    "text": "You are Claude Code, Anthropic's official CLI for Claude."
                }],
                "tools": [
                    {"name": "AskUserQuestion", "input_schema": {"type": "object"}},
                    {"name": "Bash", "input_schema": {"type": "object"}}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "claude-2.1.220-real-prompt".to_string(),
            streaming: false,
        };

        let prompt_response = session
            .process_request(&prompt_request, &scenario)
            .await
            .expect("real prompt should receive the blocking question");
        let payload = serde_json::to_value(&prompt_response.payload).expect("payload to JSON");
        let _ = writeln!(log.file, "prompt_payload={payload}");
        let tool_uses = payload["content"]
            .as_array()
            .expect("Anthropic response content should be an array")
            .iter()
            .filter(|block| block["type"] == "tool_use")
            .collect::<Vec<_>>();
        assert_eq!(payload["stop_reason"], "tool_use");
        assert_eq!(tool_uses.len(), 1, "question turn must remain blocking");
        assert_eq!(tool_uses[0]["name"], "AskUserQuestion");
        assert_eq!(
            tool_uses[0]["input"]["questions"][0]["question"],
            "Which authentication method should I implement?"
        );
        assert!(session.scenario_started);
        assert_eq!(session.requests_served, 1);
    }

    #[tokio::test]
    async fn opencode_responses_input_without_message_type_matches_initial_prompt() {
        let mut log =
            TestLog::new("opencode_responses_input_without_message_type_matches_initial_prompt");
        let scenario = parse_scenario(
            r#"
name: opencode_responses_input_without_message_type
initialPrompt: "Create a file named test.txt with content hello"
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a file named test.txt with content hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll create the file for you."
  - agentToolUse:
      toolName: writeFile
      toolCallId: opencode-write-test
      args:
        path: "test.txt"
        text: "hello"
      result: "Created test.txt"
      status: ok
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Opencode,
            "unknown".to_string(),
            None,
        );
        let request = opencode_responses_user_request_without_message_type(
            "Create a file named test.txt with content hello",
            true,
        );

        let response = session
            .process_request(&request, &scenario)
            .await
            .expect("OpenCode-style Responses input should play the scenario");
        let sse = response.sse_data.expect("streaming response should include SSE");
        let _ = writeln!(log.file, "sse={sse}");
        assert_eq!(
            collect_openai_responses_sse_text(&sse),
            "I'll create the file for you.",
            "scenario prompt should return the first scripted assistant text, not an empty minimal response"
        );

        let events = collect_openai_responses_sse_events(&sse);
        let tool_done = events
            .iter()
            .find(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_item.done")
                    && event["item"]["type"] == "function_call"
            })
            .expect("first scripted response should include the coalesced write tool call");
        assert_eq!(tool_done["item"]["call_id"], "opencode-write-test");
        assert_eq!(tool_done["item"]["name"], "write");
        assert!(
            events.iter().any(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_item.added")
                    && event["item"]["type"] == "function_call"
                    && event["item"]["call_id"] == "opencode-write-test"
            }),
            "tool call done event must be preceded by an added event for the same call"
        );
        assert!(session.scenario_started);
        assert_eq!(session.requests_served, 1);
        assert_eq!(
            session.current_event_index, 3,
            "scenario cursor should advance past the coalesced tool event"
        );
    }

    #[tokio::test]
    async fn opencode_single_user_title_prompt_remains_a_real_prompt() {
        let scenario = parse_scenario(
            r#"
name: opencode_real_title_prompt
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Generate a title for this conversation about React components"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "React Component Conversation"
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Opencode,
            "unknown".to_string(),
            None,
        );
        let response = session
            .process_request(
                &openai_chat_user_request(
                    "Generate a title for this conversation about React components",
                    false,
                ),
                &scenario,
            )
            .await
            .expect("single user title request should play the scenario");

        assert_eq!(
            response.payload["choices"][0]["message"]["content"],
            "React Component Conversation"
        );
        assert!(session.scenario_started);
        assert_eq!(session.requests_served, 1);
        assert_eq!(session.current_event_index, 2);
    }

    #[tokio::test]
    async fn gemini_operating_manual_summary_mentions_do_not_hide_real_prompt() {
        let mut log =
            TestLog::new("gemini_operating_manual_summary_mentions_do_not_hide_real_prompt");
        let scenario = parse_scenario(
            r#"
name: gemini_real_prompt_after_context
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a file named test.txt with content hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: ""
  - agentToolUse:
      toolName: writeFile
      toolCallId: gemini-write-test
      args:
        path: "test.txt"
        text: "hello"
      result: "Created test.txt"
      status: ok
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Gemini,
            "unknown".to_string(),
            None,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "system",
                        "content": "You are a non-interactive CLI agent. After completing a code modification do not provide summaries unless asked. Provide a detailed prompt for continuing our conversation only when explicitly requested."
                    },
                    {
                        "role": "user",
                        "content": "<session_context>This is setup context for our chat.</session_context>"
                    },
                    {
                        "role": "user",
                        "content": "Create a file named test.txt with content hello"
                    }
                ],
                "model": "gemini-2.5-flash"
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-gemini-real-prompt-after-context".to_string(),
            streaming: false,
        };

        let response = session
            .process_request(&request, &scenario)
            .await
            .expect("real Gemini prompt should start scenario playback");
        let _ = writeln!(log.file, "payload={}", response.payload);

        assert_ne!(
            response.payload["choices"][0]["message"]["content"], "Summary generated.",
            "incidental summary/conversation words in an agent manual must not trigger utility mode"
        );
        assert!(
            response.payload["choices"][0]["message"]["tool_calls"]
                .as_array()
                .is_some_and(|tool_calls| !tool_calls.is_empty()),
            "real prompt should receive the scripted tool call response"
        );
        assert!(session.scenario_started);
        assert_eq!(session.requests_served, 1);
    }

    #[tokio::test]
    async fn focused_instruction_summary_request_still_uses_synthetic_response() {
        let scenario = parse_scenario(
            r#"
name: explicit_instruction_summary_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a Button component in React"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I will create a Button component for you."
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "unknown".to_string(),
            None,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "system",
                        "content": "Please summarize the conversation. Return only the summary."
                    },
                    {
                        "role": "user",
                        "content": "Create a Button component in React"
                    }
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-focused-instruction-summary".to_string(),
            streaming: false,
        };

        let response = session
            .process_request(&request, &scenario)
            .await
            .expect("focused summary utility should receive synthetic response");

        assert_eq!(
            response.payload["choices"][0]["message"]["content"],
            "Summary generated."
        );
        assert!(!session.scenario_started);
        assert_eq!(session.requests_served, 0);
    }

    #[tokio::test]
    async fn opencode_summary_utility_request_does_not_advance_cursor_after_playback_started() {
        let mut log = TestLog::new(
            "opencode_summary_utility_request_does_not_advance_cursor_after_playback_started",
        );
        let scenario = parse_scenario(
            r#"
name: opencode_summary_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a Button component in React"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I will create a Button component for you."
  - userInputs:
      - relativeTime: 100
        input: "Now add TypeScript types to the Button component"
  - llmResponse:
      - assistant:
          - relativeTime: 150
            content: "I will add TypeScript types."
"#,
        );
        let mut session = make_opencode_session();

        let first = session
            .process_request(
                &openai_chat_user_request("Create a Button component in React", false),
                &scenario,
            )
            .await
            .expect("first real prompt should play scenario");
        let _ = writeln!(log.file, "first_payload={}", first.payload);
        assert_eq!(session.current_event_index, 2);
        assert_eq!(session.requests_served, 1);

        let summary_request = openai_responses_user_request(
            r#"
              The following is the text to summarize:
              <text>
              Create a Button component in React
              </text>
            "#,
            true,
        );

        let summary_response = session
            .process_request(&summary_request, &scenario)
            .await
            .expect("summary utility request should receive a synthetic response");
        let sse = summary_response.sse_data.expect("streaming summary response should be SSE");
        let _ = writeln!(log.file, "summary_sse={sse}");
        assert!(sse.contains("response.completed"));
        assert_eq!(
            collect_openai_responses_sse_text(&sse),
            "Summary generated."
        );
        assert_eq!(
            session.current_event_index, 2,
            "summary request must not advance past pending user input"
        );
        assert_eq!(
            session.requests_served, 1,
            "summary request should not count toward loop detection"
        );

        let second = session
            .process_request(
                &openai_chat_user_request(
                    "Now add TypeScript types to the Button component",
                    false,
                ),
                &scenario,
            )
            .await
            .expect("second real prompt should still receive scripted response");
        assert_eq!(
            second.payload["choices"][0]["message"]["content"],
            "I will add TypeScript types."
        );
    }

    #[tokio::test]
    async fn grok_session_title_responses_request_returns_tool_call_without_advancing_playback() {
        let mut log = TestLog::new(
            "grok_session_title_responses_request_returns_tool_call_without_advancing_playback",
        );
        let scenario = parse_scenario(
            r#"
name: grok_session_title_utility
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Reply with exactly: matcher-ok. Do not use any tools."
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "matcher-ok"
"#,
        );
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Grok,
            "unknown".to_string(),
            None,
        );

        let title_response = session
            .process_request(
                &grok_session_title_responses_request(
                    "Reply with exactly: matcher-ok. Do not use any tools.",
                    true,
                ),
                &scenario,
            )
            .await
            .expect("Grok session-title utility should receive synthetic tool call");

        let sse = title_response.sse_data.expect("title response should stream SSE");
        assert_openai_responses_sse_done_marker(&sse);
        let _ = writeln!(log.file, "title_sse={sse}");
        let events = collect_openai_responses_sse_events(&sse);
        assert_openai_responses_sse_sequence_numbers(&events);
        assert_openai_responses_sse_grok_required_fields(&events);
        let created = events
            .iter()
            .find(|event| {
                event.get("type").and_then(|value| value.as_str()) == Some("response.created")
            })
            .expect("title response should start with response.created");
        assert!(
            created["response"]["output"].as_array().is_some_and(|output| output.is_empty()),
            "Grok requires response.created.response.output to be present as []"
        );
        let in_progress = events
            .iter()
            .find(|event| {
                event.get("type").and_then(|value| value.as_str()) == Some("response.in_progress")
            })
            .expect("title response should include response.in_progress");
        assert_eq!(
            created["response"]["id"], in_progress["response"]["id"],
            "response.in_progress must preserve the response id"
        );

        let done = events
            .iter()
            .find(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_item.done")
                    && event["item"]["name"].as_str() == Some("session_title")
            })
            .expect("title response should complete a session_title function call");
        let args: serde_json::Value = serde_json::from_str(
            done["item"]["arguments"]
                .as_str()
                .expect("session_title call should include JSON arguments"),
        )
        .expect("session_title arguments should parse as JSON");
        assert_eq!(args["session_title"], "Test session");
        assert!(
            done["item"]["id"].as_str().is_some_and(|id| id.starts_with("fc_")),
            "session_title output item should use an OpenAI Responses item id: {done}"
        );
        assert_ne!(
            done["item"]["id"].as_str(),
            done["item"]["call_id"].as_str(),
            "session_title output item id should be distinct from call_id"
        );
        for event_type in [
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
        ] {
            let argument_event = events
                .iter()
                .find(|event| {
                    event.get("type").and_then(|value| value.as_str()) == Some(event_type)
                })
                .unwrap_or_else(|| panic!("title response should include {event_type}"));
            assert_eq!(
                argument_event["item_id"], done["item"]["id"],
                "{event_type} should target the completed session_title item"
            );
            assert_eq!(
                argument_event["call_id"], done["item"]["call_id"],
                "{event_type} should preserve the session_title call_id"
            );
        }
        assert_eq!(
            session.current_event_index, 0,
            "session-title request must not consume the first scenario event"
        );
        assert_eq!(
            session.requests_served, 0,
            "session-title request should not count toward loop detection"
        );
        assert!(
            !session.scenario_started,
            "session-title request should not start scenario playback"
        );
        let completed = events
            .iter()
            .find(|event| {
                event.get("type").and_then(|value| value.as_str()) == Some("response.completed")
            })
            .expect("Grok session-title response should include response.completed");
        assert_eq!(
            completed["response"]["output"][0]["call_id"], done["item"]["call_id"],
            "response.completed should preserve the completed session_title function call"
        );
        assert!(
            !events.iter().any(|event| {
                event.get("type").and_then(|value| value.as_str()) == Some("response.done")
            }),
            "Grok rejects response.done; response.completed plus data: [DONE] is terminal"
        );

        let prompt_response = session
            .process_request(
                &openai_responses_user_request(
                    "Reply with exactly: matcher-ok. Do not use any tools.",
                    true,
                ),
                &scenario,
            )
            .await
            .expect("real prompt should still receive scripted response");
        assert_eq!(
            collect_openai_responses_sse_text(
                prompt_response
                    .sse_data
                    .as_deref()
                    .expect("Grok Responses prompt should stream SSE")
            ),
            "matcher-ok"
        );
        assert_eq!(session.current_event_index, 2);
        assert_eq!(session.requests_served, 1);
    }

    #[test]
    fn openai_compatible_streaming_minimal_response_is_valid_sse() {
        let scenario = parse_scenario(
            r#"
name: streaming_minimal
timeline:
  - userInputs:
      - relativeTime: 0
        input: "expected prompt"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Expected response."
"#,
        );
        let mut session = make_session(None);
        let request = openai_chat_user_request("different unrelated request", true);
        let response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &request,
                crate::converters::ApiFormat::OpenAI,
                true,
            )
            .expect("unmatched streaming prompt should receive minimal SSE");
        let sse = response.sse_data.expect("minimal streaming response should be SSE");
        let mut saw_done = false;
        let mut checked_choices = 0usize;
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                saw_done = true;
                continue;
            }
            let chunk: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            for choice in chunk["choices"].as_array().expect("choices array") {
                assert!(
                    choice.as_object().is_some_and(|object| object.contains_key("finish_reason")),
                    "streaming choice must include finish_reason key: {choice}"
                );
                checked_choices += 1;
            }
        }
        assert!(checked_choices > 0);
        assert!(saw_done, "OpenAI chat streams should terminate with [DONE]");
        assert_eq!(
            session.current_event_index, 0,
            "minimal streaming response must not consume pending events"
        );
    }

    /// Regression guard for RA-Copilot: github-copilot-cli 1.0.40 groups
    /// streaming deltas by the `chatcmpl-…` id and rejects the stream with
    /// "missing finish_reason for choice 0" when the id changes between the
    /// content/tool-call deltas and the final finish_reason chunk. The proxy
    /// used a fresh uuid per chunk; every chunk of one OpenAI chat completion
    /// must instead share a single stable id (which is also how real OpenAI
    /// behaves). This test asserts that invariant end-to-end for a completion
    /// that streams both assistant text AND a tool call.
    #[test]
    fn openai_chat_streaming_uses_stable_id_across_all_chunks() {
        // The proxy bundles a leading `llmResponse` text turn with the next
        // `agentToolUse`, so this single streamed OpenAI response carries BOTH
        // assistant text and a tool-call — exercising every chunk-emitting path
        // in the OpenAI branch of `generate_streaming_response`.
        let scenario = parse_scenario(
            r#"
name: streaming_stable_id
timeline:
  - userInputs:
      - relativeTime: 0
        input: "run the command"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Running it now."
  - agentToolUse:
      toolName: bash
      toolCallId: call-stable-1
      args:
        command: 'echo hi'
      result: "hi\n"
      status: ok
"#,
        );
        let mut session = make_session(None);
        let request = openai_chat_user_request("run the command", true);
        let response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &request,
                crate::converters::ApiFormat::OpenAI,
                true,
            )
            .expect("matched streaming prompt should receive SSE");
        let sse = response.sse_data.expect("streaming response should be SSE");

        let mut ids = std::collections::HashSet::new();
        let mut createds = std::collections::HashSet::new();
        let mut finish_id: Option<String> = None;
        let mut delta_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut delta_chunks = 0usize;
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let chunk: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            let id = chunk["id"].as_str().expect("chunk id").to_string();
            ids.insert(id.clone());
            createds.insert(chunk["created"].clone());
            for choice in chunk["choices"].as_array().expect("choices array") {
                let delta = &choice["delta"];
                if delta.get("content").and_then(|value| value.as_str()).is_some()
                    || delta.get("tool_calls").is_some()
                    || delta.get("role").is_some()
                {
                    delta_ids.insert(id.clone());
                    delta_chunks += 1;
                }
                if choice["finish_reason"].as_str().is_some() {
                    finish_id = Some(id.clone());
                }
            }
        }

        assert!(delta_chunks > 0, "stream should carry content/role deltas");
        assert_eq!(
            ids.len(),
            1,
            "all chunks of one OpenAI chat completion must share ONE stable id, got: {ids:?}"
        );
        assert_eq!(
            createds.len(),
            1,
            "all chunks must share ONE `created` timestamp, got: {createds:?}"
        );
        let finish_id = finish_id.expect("stream must carry a finish_reason chunk");
        assert!(
            delta_ids.contains(&finish_id),
            "the finish_reason chunk's id must match the id that carried the deltas \
             (copilot groups by id): finish={finish_id} deltas={delta_ids:?}"
        );
    }

    /// Companion to the above covering the TOOL-CALL streaming path directly
    /// (the RA-Copilot bash-approval path): a completion that streams assistant
    /// text AND a tool call must keep ONE stable id across the role delta, the
    /// content deltas, the tool-call name/argument deltas, AND the final
    /// `finish_reason: "tool_calls"` chunk. This is the exact shape copilot
    /// rejected with "missing finish_reason for choice 0" when the id changed.
    #[test]
    fn openai_chat_streaming_tool_call_uses_stable_id() {
        let session = make_session(None);
        let mut args = std::collections::HashMap::new();
        args.insert(
            "command".to_string(),
            serde_yaml::Value::String("echo hi >> notes.md".to_string()),
        );
        let aggregate = AggregatedResponse {
            assistant_text: "I'll record that now.".to_string(),
            tool_calls: vec![ToolCall {
                id: "call_bash_1".to_string(),
                name: "bash".to_string(),
                args,
            }],
            thinking_steps: Vec::new(),
            usage: None,
            hold_ms: None,
        };
        let response = session
            .generate_streaming_response(aggregate, crate::converters::ApiFormat::OpenAI)
            .expect("tool-call streaming response");
        let sse = response.sse_data.expect("tool-call stream should be SSE");

        let mut ids = std::collections::HashSet::new();
        let mut finish_reason: Option<String> = None;
        let mut finish_id: Option<String> = None;
        let mut saw_tool_call = false;
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let chunk: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            let id = chunk["id"].as_str().expect("chunk id").to_string();
            ids.insert(id.clone());
            for choice in chunk["choices"].as_array().expect("choices array") {
                if choice["delta"].get("tool_calls").is_some() {
                    saw_tool_call = true;
                }
                if let Some(reason) = choice["finish_reason"].as_str() {
                    finish_reason = Some(reason.to_string());
                    finish_id = Some(id.clone());
                }
            }
        }

        assert!(
            saw_tool_call,
            "tool-call stream must emit tool_calls deltas"
        );
        assert_eq!(
            ids.len(),
            1,
            "all chunks (incl. tool-call + finish) must share ONE id, got: {ids:?}"
        );
        assert_eq!(
            finish_reason.as_deref(),
            Some("tool_calls"),
            "a completion with tool calls must finish with tool_calls"
        );
        assert_eq!(
            finish_id,
            ids.into_iter().next(),
            "finish_reason chunk id must equal the shared completion id"
        );
    }

    #[test]
    fn unmatched_user_prompt_with_future_user_inputs_does_not_advance() {
        let mut log =
            TestLog::new("unmatched_user_prompt_with_future_user_inputs_does_not_advance");
        let scenario = parse_scenario(
            r#"
name: extra_prompt
timeline:
  - userInputs:
      - relativeTime: 0
        input: "hello"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Hello from the scenario."
  - userInputs:
      - relativeTime: 100
        input: "show me files"
  - llmResponse:
      - assistant:
          - relativeTime: 150
            content: "Showing files now."
"#,
        );
        let mut session = make_session(None);
        let extra_prompt = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "what is the weather today"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-extra-user-prompt".to_string(),
            streaming: false,
        };

        let extra_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &extra_prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("unmatched prompt should receive a minimal response");
        let _ = writeln!(log.file, "extra_payload={}", extra_response.payload);
        assert!(
            extra_response.payload["choices"][0]["message"]["content"].is_null(),
            "unmatched prompt should not consume scripted assistant text"
        );
        assert_eq!(
            session.current_event_index, 0,
            "unmatched prompt must leave future userInputs available"
        );

        let matching_prompt = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "hello"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-matching-user-prompt".to_string(),
            streaming: false,
        };

        let matching_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &matching_prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("matching prompt should still receive the scripted response");
        let matching_content = matching_response.payload["choices"][0]["message"]["content"]
            .as_str()
            .expect("scripted response content");
        assert_eq!(matching_content, "Hello from the scenario.");
    }

    #[test]
    fn later_user_input_does_not_match_before_pending_user_input() {
        let mut log = TestLog::new("later_user_input_does_not_match_before_pending_user_input");
        let scenario = parse_scenario(
            r#"
name: ordered_prompts
timeline:
  - userInputs:
      - relativeTime: 0
        input: "first command"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "First response"
  - userInputs:
      - relativeTime: 100
        input: "second command"
  - llmResponse:
      - assistant:
          - relativeTime: 150
            content: "Second response"
"#,
        );
        let mut session = make_session(None);

        let early_later_prompt = openai_chat_user_request("second command", false);
        let early_later_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &early_later_prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("out-of-order prompt should receive a minimal response");
        let _ = writeln!(
            log.file,
            "early_later_payload={}",
            early_later_response.payload
        );
        assert!(
            early_later_response.payload["choices"][0]["message"]["content"].is_null(),
            "out-of-order prompt must not consume the later scripted response"
        );
        assert_eq!(
            session.current_event_index, 0,
            "out-of-order prompt must leave the first userInputs block pending"
        );

        let first_prompt = openai_chat_user_request("first command", false);
        let first_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &first_prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("first prompt should still receive its scripted response");
        assert_eq!(
            first_response.payload["choices"][0]["message"]["content"],
            "First response"
        );

        let second_prompt = openai_chat_user_request("second command", false);
        let second_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &second_prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("second prompt should match after the first prompt is consumed");
        assert_eq!(
            second_response.payload["choices"][0]["message"]["content"],
            "Second response"
        );
    }

    #[test]
    fn role_session_matches_role_user_input_after_unmatched_global_input() {
        let scenario = parse_scenario(
            r#"
name: sub_agent_prompt
timeline:
  - userInputs:
      - relativeTime: 0
        input: "main prompt"
  - role: main_agent
    llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Main response"
  - role: sub_agent
    userInputs:
      - relativeTime: 0
        input: "Create unit tests for src/validate.rs"
  - role: sub_agent
    llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Sub-agent response"
"#,
        );
        let mut session = make_session(Some("sub_agent"));
        session.agent_type = tool_profiles::AgentSoftware::Codex;

        let request = openai_responses_user_request("Create unit tests for src/validate.rs", false);
        let response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("sub-agent prompt should match the role-scoped user input");

        assert_eq!(
            response.payload["output"][0]["content"][0]["text"],
            "Sub-agent response"
        );
        assert_eq!(
            session.current_event_index, 4,
            "sub-agent session must consume the role-scoped input and response"
        );
    }

    #[test]
    fn unmatched_tool_result_after_agent_tool_use_does_not_advance() {
        let mut log = TestLog::new("unmatched_tool_result_after_agent_tool_use_does_not_advance");
        let scenario = parse_scenario(
            r#"
name: extra_tool_result
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Run test command"
  - agentToolUse:
      toolName: runCmd
      args:
        cmd: "echo test"
      result: "test"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Test completed successfully"
"#,
        );
        let mut session = make_session(None);
        let prompt = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "run test"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-tool-prompt".to_string(),
            streaming: false,
        };

        let first = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("no-userInput scenario should start sequentially");
        let _ = writeln!(log.file, "first_payload={}", first.payload);
        assert_eq!(
            session.current_event_index, 2,
            "initial response should consume the coalesced agentToolUse"
        );

        let unrelated_tool_result = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": "Run test command",
                        "tool_calls": [{
                            "id": "call1",
                            "type": "function",
                            "function": {
                                "name": "runCmd",
                                "arguments": "{\"cmd\":\"echo test\"}"
                            }
                        }]
                    },
                    {
                        "role": "tool",
                        "tool_call_id": "call1",
                        "content": "unrelated tool result"
                    }
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-unrelated-tool-result".to_string(),
            streaming: false,
        };

        let extra_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::NextResponse,
                &unrelated_tool_result,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("unmatched tool result should receive a minimal response");
        let _ = writeln!(log.file, "extra_tool_payload={}", extra_response.payload);
        assert!(
            extra_response.payload["choices"][0]["message"]["content"].is_null(),
            "unmatched tool result should not consume the follow-up response"
        );
        assert_eq!(
            session.current_event_index, 2,
            "unmatched tool result must not advance past the pending follow-up"
        );

        let matching_tool_result = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": "Run test command",
                        "tool_calls": [{
                            "id": "call1",
                            "type": "function",
                            "function": {
                                "name": "runCmd",
                                "arguments": "{\"cmd\":\"echo test\"}"
                            }
                        }]
                    },
                    {
                        "role": "tool",
                        "tool_call_id": "call1",
                        "content": "test"
                    }
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-matching-tool-result".to_string(),
            streaming: false,
        };

        let matching_response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::NextResponse,
                &matching_tool_result,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("matching tool result should receive the scripted follow-up");
        let matching_content = matching_response.payload["choices"][0]["message"]["content"]
            .as_str()
            .expect("scripted follow-up content");
        assert_eq!(matching_content, "Test completed successfully");
    }

    #[test]
    fn grok_write_file_created_tool_result_advances_to_follow_up_response() {
        let mut log =
            TestLog::new("grok_write_file_created_tool_result_advances_to_follow_up_response");
        let scenario = parse_scenario(
            r#"
name: grok_write_follow_up
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll create a greeting file for you."
  - agentToolUse:
      toolName: writeFile
      args:
        path: greeting.txt
        text: Hello from launcher test
      result: File created
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Created greeting.txt successfully"
"#,
        );
        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Grok;

        let prompt = openai_responses_user_request("Write a greeting file", true);
        let first = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &prompt,
                crate::converters::ApiFormat::OpenAIResponses,
                true,
            )
            .expect("initial prompt should produce Grok write tool call");
        let first_sse = first.sse_data.as_deref().expect("streaming response");
        let _ = writeln!(log.file, "first_sse={first_sse}");
        assert!(
            first_sse.contains("\"name\":\"write\""),
            "initial Grok response should use current write tool shape: {first_sse}"
        );
        assert_eq!(
            session.current_event_index, 2,
            "initial response should consume the scripted write tool use"
        );

        let follow_up_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": "call_grok_write",
                    "output": "The file /tmp/ah-launcher/greeting.txt has been created."
                }],
                "stream": true
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-grok-write-follow-up".to_string(),
            streaming: true,
        };

        let follow_up = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::NextResponse,
                &follow_up_request,
                crate::converters::ApiFormat::OpenAIResponses,
                true,
            )
            .expect("Grok write success output should advance to follow-up response");
        let sse = follow_up.sse_data.as_deref().expect("streaming follow-up");
        let _ = writeln!(log.file, "follow_up_sse={sse}");
        assert_eq!(
            collect_openai_responses_sse_text(sse),
            "Created greeting.txt successfully"
        );
        assert_eq!(
            session.current_event_index, 3,
            "follow-up response should advance past the terminal llmResponse"
        );
    }

    #[test]
    fn scripted_edit_tool_use_consumes_following_agent_edits_without_duplicate_tool_call() {
        let mut log = TestLog::new(
            "scripted_edit_tool_use_consumes_following_agent_edits_without_duplicate_tool_call",
        );
        let scenario = parse_scenario(
            r#"
name: edit_tool_with_agent_edits_metadata
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Update the greeting"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "I'll update the greeting."
  - agentToolUse:
      toolName: editFile
      toolCallId: edit-hello-1
      args:
        file_path: hello.py
        old_string: print("Hello")
        new_string: print("Hello from Grok")
      result: File edited
      status: ok
  - agentEdits:
      path: hello.py
      linesAdded: 0
      linesRemoved: 0
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Done."
"#,
        );
        let mut session = make_session(None);
        session.agent_type = tool_profiles::AgentSoftware::Grok;

        let prompt = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "Update the greeting"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-edit-tool-with-agent-edits-metadata".to_string(),
            streaming: false,
        };

        let response = session
            .find_response_for_user_input(
                &scenario,
                &prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("prompt should produce only the scripted edit tool call");
        let _ = writeln!(log.file, "payload={}", response.payload);

        let tool_calls = response.payload["choices"][0]["message"]["tool_calls"]
            .as_array()
            .expect("response should include tool calls");
        assert_eq!(
            tool_calls.len(),
            1,
            "agentEdits metadata after editFile must not become a duplicate tool call"
        );
        assert_eq!(
            tool_calls[0]["function"]["name"].as_str(),
            Some("search_replace"),
            "Grok editFile should map to the native edit tool"
        );
        assert_eq!(
            tool_calls[0]["id"].as_str(),
            Some("edit-hello-1"),
            "the scripted edit tool id should be preserved"
        );
        assert_eq!(
            session.current_event_index, 4,
            "agentEdits metadata should still be consumed so it is not replayed"
        );
    }

    #[test]
    fn agent_edit_tool_result_can_advance_to_follow_up_response() {
        let mut log = TestLog::new("agent_edit_tool_result_can_advance_to_follow_up_response");
        let scenario = parse_scenario(
            r#"
name: agent_edit_follow_up
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Create a marker file"
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Creating the marker file."
  - agentEdits:
      path: ".fs_test_marker"
      linesAdded: 1
      linesRemoved: 0
  - llmResponse:
      - assistant:
          - relativeTime: 50
            content: "Done."
"#,
        );
        let mut session = make_session(None);
        let prompt = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "Create a marker file"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-agent-edit-prompt".to_string(),
            streaming: false,
        };

        let first = session
            .find_response_for_user_input(
                &scenario,
                &prompt,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("prompt should produce an agentEdits tool call");
        let _ = writeln!(log.file, "first_payload={}", first.payload);
        let tool_call_id = first.payload["choices"][0]["message"]["tool_calls"][0]["id"]
            .as_str()
            .expect("agentEdits should produce a tool call id")
            .to_string();
        let tool_name = first.payload["choices"][0]["message"]["tool_calls"][0]["function"]["name"]
            .as_str()
            .expect("agentEdits should produce a tool name")
            .to_string();
        let tool_result = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "assistant",
                        "content": "Creating the marker file.",
                        "tool_calls": [{
                            "id": tool_call_id.clone(),
                            "type": "function",
                            "function": {
                                "name": tool_name,
                                "arguments": "{}"
                            }
                        }]
                    },
                    {
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": "Edited .fs_test_marker"
                    }
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-agent-edit-result".to_string(),
            streaming: false,
        };

        let follow_up = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::NextResponse,
                &tool_result,
                crate::converters::ApiFormat::OpenAI,
                false,
            )
            .expect("agentEdits tool result should advance by cursor fallback");
        let payload = serde_json::to_string(&follow_up.payload).expect("serialize follow-up");
        let _ = writeln!(log.file, "follow_up_payload={payload}");
        assert!(
            payload.contains("Done."),
            "tool-result follow-up should return the next llmResponse"
        );
    }

    #[test]
    fn openai_chat_non_streaming_tool_calls_finish_with_tool_calls() {
        let session = make_session(None);
        let response = session
            .generate_api_response(
                AggregatedResponse {
                    assistant_text: "Creating the file.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "call_create".to_string(),
                        name: "bash".to_string(),
                        args: HashMap::from([(
                            "command".to_string(),
                            serde_yaml::Value::String("printf hello > test.txt".to_string()),
                        )]),
                    }],
                    thinking_steps: Vec::new(),
                    usage: None,
                    hold_ms: None,
                },
                crate::converters::ApiFormat::OpenAI,
            )
            .expect("OpenAI Chat response should be generated");

        assert_eq!(
            response.payload["choices"][0]["finish_reason"],
            "tool_calls"
        );
        assert!(
            response.payload["choices"][0]["message"]["tool_calls"]
                .as_array()
                .is_some_and(|tool_calls| !tool_calls.is_empty()),
            "tool completion should include tool_calls"
        );
    }

    #[test]
    fn extract_system_prompt_anthropic_string() {
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "system": "You are a sub-agent for code review.",
                "messages": [
                    {"role": "user", "content": "review this code"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let result = extract_system_prompt_from_request(&request);
        assert_eq!(
            result,
            Some("You are a sub-agent for code review.".to_string())
        );
    }

    #[test]
    fn extract_system_prompt_anthropic_array() {
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "system": [
                    {"type": "text", "text": "You are a sub-agent."},
                    {"type": "text", "text": "Follow these rules."}
                ],
                "messages": [
                    {"role": "user", "content": "hello"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let result = extract_system_prompt_from_request(&request);
        assert_eq!(
            result,
            Some("You are a sub-agent.\nFollow these rules.".to_string())
        );
    }

    #[test]
    fn extract_system_prompt_openai_format() {
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "system", "content": "You are a sub-agent helper."},
                    {"role": "user", "content": "do something"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let result = extract_system_prompt_from_request(&request);
        assert_eq!(result, Some("You are a sub-agent helper.".to_string()));
    }

    #[test]
    fn antigravity_file_edit_uses_live_workspace_instead_of_stale_proxy_root() {
        let mut log =
            TestLog::new("antigravity_file_edit_uses_live_workspace_instead_of_stale_proxy_root");
        // Both roots must be absolute ON THIS HOST. The literals this replaces
        // (`/tmp/stale-source-workspace`, `/tmp/visible-rest-workspace/...`)
        // are not absolute on Windows — `Path::is_absolute()` is false without
        // a drive prefix — so `antigravity_workspace_root_from_request`
        // correctly refused them and the product returned
        // "AntiGravity file edit requires an absolute active workspace in the
        // live request". That is the PRODUCT behaving as designed against a
        // fixture that could only ever be valid on unix; the assertion under
        // test (live root beats stale root) is platform-independent, so the
        // fixture is what changes.
        let stale_dir = tempfile::tempdir().expect("stale workspace tempdir");
        let live_dir = tempfile::tempdir().expect("live workspace tempdir");
        let stale_root = stale_dir.path().to_path_buf();
        let live_root = dunce::canonicalize(live_dir.path())
            .expect("live workspace tempdir should canonicalize");
        assert!(
            stale_root.is_absolute() && live_root.is_absolute(),
            "both fixture roots must be absolute on this platform"
        );
        let live_root = live_root.to_string_lossy().into_owned();
        let mut session = ScenarioSession::new(
            "antigravity-live-workspace".to_string(),
            Arc::new(tool_profiles::ToolProfiles::with_workspace_root(
                &stale_root,
            )),
            tool_profiles::AgentSoftware::AntiGravity,
            "1.0.15".to_string(),
            None,
        );
        session.declared_tools = tool_profiles::DeclaredTools::from_names(["write_to_file"]);

        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAI,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [{
                    "role": "system",
                    "content": format!(
                        "The user has 1 active workspaces, each defined by a URI and a CorpusName. \
                         Multiple URIs potentially map to the same CorpusName. \
                         The mapping is shown as follows in the format [URI] -> [CorpusName]:\n\
                         {live_root} -> {live_root}\n\
                         Code relating to the user's requests should be written there."
                    )
                }]
            }),
            headers: HashMap::new(),
            request_id: "antigravity-live-workspace-request".to_string(),
            streaming: false,
        };
        let edit_data: AgentEditsData = serde_yaml::from_str(
            r#"
files:
  - path: .fs_test_marker
    content: written_by_antigravity
    mode: create
verifyWrite: true
"#,
        )
        .expect("parse AntiGravity file edit fixture");

        let aggregate = session
            .process_response_parts(
                vec![ResponsePart::FileEdit(edit_data.clone())],
                Some(&request),
            )
            .expect("live AntiGravity workspace should produce a native file tool call");
        log.record("aggregate", &aggregate);
        assert_eq!(aggregate.tool_calls.len(), 1, "log={}", log.path.display());
        let call = &aggregate.tool_calls[0];
        assert_eq!(call.name, "write_to_file", "log={}", log.path.display());
        // Native separator, not a hardcoded `/`: the mapper joins through
        // `Path`, so on Windows this is `...\.fs_test_marker`.
        let expected_target = std::path::Path::new(&live_root)
            .join(".fs_test_marker")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            call.args.get("TargetFile").and_then(serde_yaml::Value::as_str),
            Some(expected_target.as_str()),
            "log={}",
            log.path.display()
        );
        assert_eq!(
            call.args.get("CodeContent").and_then(serde_yaml::Value::as_str),
            Some("written_by_antigravity"),
            "log={}",
            log.path.display()
        );
        assert_eq!(
            call.args.get("Overwrite").and_then(serde_yaml::Value::as_bool),
            Some(true),
            "log={}",
            log.path.display()
        );

        let missing_mapping = ProxyRequest {
            payload: serde_json::json!({
                "messages": [{"role": "system", "content": "No active workspace declared."}]
            }),
            request_id: "antigravity-missing-workspace-request".to_string(),
            ..request
        };
        let error = session
            .process_response_parts(
                vec![ResponsePart::FileEdit(edit_data)],
                Some(&missing_mapping),
            )
            .expect_err("AntiGravity file edits must fail closed without a live workspace");
        log.record("missing_workspace_error", &error.to_string());
        assert!(
            error.to_string().contains("absolute active workspace"),
            "unexpected failure: {error}; log={}",
            log.path.display()
        );
    }

    #[test]
    fn extract_system_prompt_none_when_absent() {
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "hello"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let result = extract_system_prompt_from_request(&request);
        assert_eq!(result, None);
    }

    #[test]
    fn identify_role_from_prompt_contains_system_prompt() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: prompt_contains_test
server:
  mode: mock
  llmApiStyle: anthropic
  roles:
    main_agent:
      llmApiStyle: anthropic
    sub_agent:
      llmApiStyle: anthropic
      promptContains: "sub-agent"
timeline: []
"#,
        );
        // Request with "sub-agent" in system prompt should match sub_agent role
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "system": "You are a sub-agent for code review.",
                "messages": [
                    {"role": "user", "content": "review this code"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, Some("sub_agent".to_string()));
    }

    /// An agent titling its OWN session does not consume a scenario step.
    ///
    /// Claude Code issues this from inside a live session, so it arrives with
    /// the session's whole tool catalogue attached and looks — to the guard
    /// that normally separates housekeeping from conversation — exactly like a
    /// real turn. It then eats the next scripted response, and the request that
    /// actually needed it gets "scenario exhausted" instead. Since the wrapped
    /// session text is the loop's own prompt, the eaten step is always the
    /// right one, which is what makes the symptom so far from the cause.
    #[test]
    fn an_agent_titling_its_own_session_is_housekeeping_even_with_tools_attached() {
        let title_request = serde_json::json!({
            "system": [{
                "type": "text",
                "text": "You are a Claude agent. Generate a concise, sentence-case title (3-7 \
                         words) for this coding session. Return JSON with a single \"title\" field."
            }],
            "tools": [{"name": "Read"}, {"name": "Write"}],
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": "<session>\n# External Design Review\n\nYou are a beta reviewer.\n</session>"
                }]
            }]
        });
        assert!(
            ScenarioSession::is_wrapped_session_title_request(&title_request),
            "a titling turn carrying the session in <session> tags is housekeeping"
        );

        // The instruction alone is NOT enough: a scenario may legitimately ask
        // a model for a title, and that request must still be answered from the
        // scenario.
        let scripted_title_prompt = serde_json::json!({
            "system": [{
                "type": "text",
                "text": "Generate a concise title. Return JSON with a single \"title\" field."
            }],
            "messages": [{"role": "user", "content": "Name this release."}]
        });
        assert!(!ScenarioSession::is_wrapped_session_title_request(
            &scripted_title_prompt
        ));
    }

    /// Two roles whose prompts share a header are separated by a COMBINATION of
    /// markers, and by what a role must not contain.
    ///
    /// This is the shape an orchestration loop actually produces: the same
    /// reviewer template dispatched twice with only the lens differing, and a
    /// refinement round addressed to two reviewers by name. A single marker
    /// cannot tell those apart, and roles are scanned in unspecified order, so
    /// without this the answer to a review prompt is a coin toss.
    #[test]
    fn a_role_can_require_several_markers_and_forbid_others() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: multi_marker_roles
server:
  mode: mock
  roles:
    review_alpha:
      promptContains: ["External Design Review", "alpha"]
    review_other:
      promptContains: "External Design Review"
      promptExcludes: "alpha"
timeline: []
"#,
        );

        let ask = |prompt: &str| {
            let request = ProxyRequest {
                client_format: crate::converters::ApiFormat::Anthropic,
                mode: crate::proxy::ProxyMode::Scenario,
                payload: serde_json::json!({
                    "messages": [{"role": "user", "content": prompt}]
                }),
                headers: std::collections::HashMap::new(),
                request_id: "multi-marker".to_string(),
                streaming: false,
            };
            player.identify_role(&request, &scenario)
        };

        assert_eq!(
            ask("# External Design Review\n\nYou are reviewing as alpha."),
            Some("review_alpha".to_string())
        );
        assert_eq!(
            ask("# External Design Review\n\nYou are reviewing as beta."),
            Some("review_other".to_string())
        );
        // A prompt carrying only one of a role's required markers is NOT that
        // role — the point of a combination is that all of it has to hold.
        assert_eq!(ask("alpha, but no review header here"), None);
    }

    #[test]
    fn identify_role_prompt_contains_checks_user_prompt_fallback() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: prompt_contains_user_test
server:
  mode: mock
  llmApiStyle: anthropic
  roles:
    helper:
      llmApiStyle: anthropic
      promptContains: "special-marker"
timeline: []
"#,
        );
        // No system prompt, but user message contains the marker
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {"role": "user", "content": "Please do this special-marker task"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, Some("helper".to_string()));
    }

    #[test]
    fn identify_role_prompt_contains_checks_codex_agent_message_payload() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: codex_agent_message_role
server:
  mode: mock
  llmApiStyle: openai
  roles:
    main_agent:
      llmApiStyle: openai
    sub_agent:
      llmApiStyle: openai
      promptContains: "You are a sub-agent. Create unit tests"
timeline: []
"#,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "agent_message",
                    "author": "/root",
                    "recipient": "/root/validation_tests",
                    "content": [{
                        "type": "input_text",
                        "text": "Message Type: NEW_TASK\nTask name: /root/validation_tests\nPayload:\n"
                    }, {
                        "type": "encrypted_content",
                        "encrypted_content": "You are a sub-agent. Create unit tests for src/validate.rs."
                    }]
                }]
            }),
            headers: std::collections::HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            request_id: "codex-agent-message-role".to_string(),
            streaming: true,
        };

        assert_eq!(
            player.identify_role(&request, &scenario),
            Some("sub_agent".to_string())
        );
    }

    #[test]
    fn identify_role_prompt_contains_no_match() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: prompt_contains_no_match_test
server:
  mode: mock
  llmApiStyle: anthropic
  roles:
    sub_agent:
      llmApiStyle: anthropic
      promptContains: "sub-agent"
timeline: []
"#,
        );
        // Request without the marker should not match
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "system": "You are a main agent.",
                "messages": [
                    {"role": "user", "content": "do something"}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test".to_string(),
            streaming: false,
        };
        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, None);
    }

    #[test]
    fn identify_role_explicit_header_takes_priority_over_prompt_contains() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: priority_test
server:
  mode: mock
  llmApiStyle: anthropic
  roles:
    main_agent:
      llmApiStyle: anthropic
    sub_agent:
      llmApiStyle: anthropic
      promptContains: "sub-agent"
timeline: []
"#,
        );
        // Request has both an explicit header AND a matching system prompt
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "system": "You are a sub-agent.",
                "messages": [
                    {"role": "user", "content": "hello"}
                ]
            }),
            headers: {
                let mut h = std::collections::HashMap::new();
                h.insert("x-ah-e2e-role".to_string(), "main_agent".to_string());
                h
            },
            request_id: "test".to_string(),
            streaming: false,
        };
        // Explicit header should win
        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, Some("main_agent".to_string()));
    }

    #[test]
    fn identify_role_allows_main_agent_key_to_route_sub_agent_prompt() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: inherited_key_sub_agent_test
server:
  mode: mock
  llmApiStyle: anthropic
  roles:
    main_agent:
      llmApiStyle: anthropic
    sub_agent:
      llmApiStyle: anthropic
      promptContains: "Create comprehensive unit tests for the utils module"
timeline: []
"#,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "user",
                        "content": "Create comprehensive unit tests for the utils module at src/utils.rs."
                    }
                ]
            }),
            headers: {
                let mut h = std::collections::HashMap::new();
                h.insert("x-api-key".to_string(), "test-key-main_agent".to_string());
                h
            },
            request_id: "test".to_string(),
            streaming: false,
        };

        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, Some("sub_agent".to_string()));
    }

    #[test]
    fn identify_role_routes_codex_responses_sub_agent_prompt_with_parent_history() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: inherited_key_codex_sub_agent_test
server:
  mode: mock
  llmApiStyle: openai
  roles:
    main_agent:
      llmApiStyle: openai
    sub_agent:
      llmApiStyle: openai
      promptContains: "Create unit tests for src/validate.rs"
timeline: []
"#,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": "Create a data validation module for the project. Read the existing config, create the module with validation helpers, run the linter, then delegate test creation to a sub-agent.\n"
                        }]
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": "You are a sub-agent. Create unit tests for src/validate.rs.\nCreate comprehensive unit tests for the validation module at src/validate.rs."
                        }]
                    }
                ]
            }),
            headers: {
                let mut h = std::collections::HashMap::new();
                h.insert(
                    "authorization".to_string(),
                    "Bearer test-key-main_agent".to_string(),
                );
                h
            },
            request_id: "test-codex-sub-agent-with-parent-history".to_string(),
            streaming: false,
        };

        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, Some("sub_agent".to_string()));
    }

    #[test]
    fn codex_sub_agent_prompt_with_parent_history_returns_role_scoped_tool_call() {
        let scenario = parse_scenario(
            r#"
name: codex_sub_agent_tool_call
timeline:
  - userInputs:
      - relativeTime: 0
        input: "main prompt"
  - role: main_agent
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Main response"
  - role: sub_agent
    userInputs:
      - relativeTime: 0
        input: "Create unit tests for src/validate.rs"
  - role: sub_agent
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Sub-agent response"
  - role: sub_agent
    agentToolUse:
      toolName: readFile
      toolCallId: codex-sub-read-validate
      args:
        path: "src/validate.rs"
"#,
        );
        let mut session = make_session(Some("sub_agent"));
        session.agent_type = tool_profiles::AgentSoftware::Codex;

        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": "main prompt"
                        }]
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": "Create unit tests for src/validate.rs"
                        }]
                    }
                ],
                "stream": false
            }),
            headers: std::collections::HashMap::new(),
            request_id: "test-codex-sub-agent-tool-call".to_string(),
            streaming: false,
        };

        let response = session
            .find_next_scenario_event(
                &scenario,
                AgentExpectation::AssistantResponse,
                &request,
                crate::converters::ApiFormat::OpenAIResponses,
                false,
            )
            .expect("sub-agent prompt should return its role-scoped tool call");

        let output = response.payload["output"].as_array().expect("Responses output");
        assert!(
            output.iter().any(|item| {
                item.get("type").and_then(|value| value.as_str()) == Some("function_call")
                    && item.get("call_id").and_then(|value| value.as_str())
                        == Some("codex-sub-read-validate")
            }),
            "sub-agent response must include the scripted readFile tool call: {output:#?}"
        );
        assert_eq!(session.current_event_index, 5);
    }

    #[test]
    fn identify_role_keeps_inherited_key_sub_agent_tool_result_on_sub_agent_session() {
        let player = make_player();
        let scenario = parse_scenario(
            r#"
name: inherited_key_sub_agent_tool_result_test
server:
  mode: mock
  llmApiStyle: anthropic
  roles:
    main_agent:
      llmApiStyle: anthropic
    sub_agent:
      llmApiStyle: anthropic
      promptContains: "Create comprehensive unit tests for the utils module"
timeline: []
"#,
        );
        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "messages": [
                    {
                        "role": "user",
                        "content": "Create comprehensive unit tests for the utils module at src/utils.rs."
                    },
                    {
                        "role": "assistant",
                        "content": [
                            {
                                "type": "tool_use",
                                "id": "claude-sub-read-utils",
                                "name": "Read",
                                "input": {"file_path": "src/utils.rs"}
                            }
                        ]
                    },
                    {
                        "role": "user",
                        "content": [
                            {
                                "type": "tool_result",
                                "tool_use_id": "claude-sub-read-utils",
                                "content": "source file contents"
                            }
                        ]
                    }
                ]
            }),
            headers: {
                let mut h = std::collections::HashMap::new();
                h.insert("x-api-key".to_string(), "test-key-main_agent".to_string());
                h
            },
            request_id: "test-sub-agent-tool-result".to_string(),
            streaming: false,
        };

        let role = player.identify_role(&request, &scenario);
        assert_eq!(role, Some("sub_agent".to_string()));
    }

    #[test]
    fn identify_role_reuses_codex_prompt_cache_key_for_sub_agent_tool_result() {
        let mut player = make_player();
        let scenario = parse_scenario(
            r#"
name: codex_prompt_cache_role_test
server:
  mode: mock
  llmApiStyle: openai
  roles:
    main_agent:
      llmApiStyle: openai
    sub_agent:
      llmApiStyle: openai
      promptContains: "You are a sub-agent. Create unit tests"
timeline: []
"#,
        );
        let mut headers = std::collections::HashMap::new();
        headers.insert(
            "authorization".to_string(),
            "Bearer test-key-main_agent".to_string(),
        );
        let initial_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "prompt_cache_key": "codex-child-cache-key",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "You are a sub-agent. Create unit tests for src/validate.rs."
                    }]
                }]
            }),
            headers: headers.clone(),
            request_id: "test-codex-sub-agent-initial".to_string(),
            streaming: false,
        };
        let tool_result_request = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "prompt_cache_key": "codex-child-cache-key",
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-sub-read-validate",
                    "output": "source file contents"
                }]
            }),
            headers,
            request_id: "test-codex-sub-agent-tool-result".to_string(),
            streaming: false,
        };

        let initial_role =
            player.identify_role_for_session(&initial_request, &scenario, "test-key-main_agent");
        let tool_result_role = player.identify_role_for_session(
            &tool_result_request,
            &scenario,
            "test-key-main_agent",
        );

        assert_eq!(initial_role, Some("sub_agent".to_string()));
        assert_eq!(
            tool_result_role,
            Some("sub_agent".to_string()),
            "Codex child tool-result turns only carry prompt_cache_key, not the delegated prompt"
        );
    }

    #[test]
    fn identify_role_scopes_shared_codex_prompt_cache_key_by_thread_id() {
        let mut log =
            TestLog::new("identify_role_scopes_shared_codex_prompt_cache_key_by_thread_id");
        let mut player = make_player();
        let scenario = parse_scenario(
            r#"
name: codex_thread_role_cache_test
server:
  mode: mock
  llmApiStyle: openai
  roles:
    main_agent:
      llmApiStyle: openai
    sub_agent:
      llmApiStyle: openai
      promptContains: "You are a sub-agent. Create unit tests"
timeline: []
"#,
        );
        let headers = HashMap::from([(
            "authorization".to_string(),
            "Bearer test-key-main_agent".to_string(),
        )]);
        let child_initial = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "client_metadata": {"thread_id": "codex-child-thread"},
                "prompt_cache_key": "shared-codex-prompt-cache",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "You are a sub-agent. Create unit tests for src/validate.rs."
                    }]
                }]
            }),
            headers: headers.clone(),
            request_id: "test-codex-child-initial-shared-cache".to_string(),
            streaming: false,
        };
        let main_follow_up = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "client_metadata": {"thread_id": "codex-main-thread"},
                "prompt_cache_key": "shared-codex-prompt-cache",
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-main-spawn",
                    "output": {"agent_id": "child-1"}
                }]
            }),
            headers: headers.clone(),
            request_id: "test-codex-main-follow-up-shared-cache".to_string(),
            streaming: false,
        };
        let child_follow_up = ProxyRequest {
            client_format: crate::converters::ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "client_metadata": {"thread_id": "codex-child-thread"},
                "prompt_cache_key": "shared-codex-prompt-cache",
                "input": [{
                    "type": "function_call_output",
                    "call_id": "codex-child-test",
                    "output": "tests passed"
                }]
            }),
            headers,
            request_id: "test-codex-child-follow-up-shared-cache".to_string(),
            streaming: false,
        };

        let child_initial_role =
            player.identify_role_for_session(&child_initial, &scenario, "test-key-main_agent");
        let main_follow_up_role =
            player.identify_role_for_session(&main_follow_up, &scenario, "test-key-main_agent");
        let main_lookup_role = player.role_name_for_request(&main_follow_up, &scenario);
        let child_follow_up_role =
            player.identify_role_for_session(&child_follow_up, &scenario, "test-key-main_agent");
        let child_lookup_role = player.role_name_for_request(&child_follow_up, &scenario);
        log.record("child initial request", &child_initial);
        log.record("main follow-up request", &main_follow_up);
        log.record("child follow-up request", &child_follow_up);
        log.record("child initial role", &child_initial_role);
        log.record("main follow-up role", &main_follow_up_role);
        log.record("main lookup role", &main_lookup_role);
        log.record("child follow-up role", &child_follow_up_role);
        log.record("child lookup role", &child_lookup_role);
        log.record("role cache", &player.role_cache);

        assert_eq!(child_initial_role, Some("sub_agent".to_string()));
        assert_eq!(
            main_follow_up_role,
            Some("main_agent".to_string()),
            "the child's cached role must not override its parent when Codex shares a prompt_cache_key"
        );
        assert_eq!(
            main_lookup_role,
            Some("main_agent".to_string()),
            "response-side role lookup must use the same thread-scoped cache identity"
        );
        assert_eq!(
            child_follow_up_role,
            Some("sub_agent".to_string()),
            "the parent turn must not overwrite or invalidate the child's cached role"
        );
        assert_eq!(
            child_lookup_role,
            Some("sub_agent".to_string()),
            "response-side lookup must preserve the child's thread-scoped role"
        );
    }

    #[test]
    fn scenario_session_key_separates_roles_for_shared_api_key() {
        assert_eq!(
            scenario_session_key("test-key-main_agent", Some("main_agent")),
            "test-key-main_agent::main_agent"
        );
        assert_eq!(
            scenario_session_key("test-key-main_agent", Some("sub_agent")),
            "test-key-main_agent::sub_agent"
        );
        assert_ne!(
            scenario_session_key("test-key-main_agent", Some("main_agent")),
            scenario_session_key("test-key-main_agent", Some("sub_agent")),
            "main and sub-agent playback cursors must not share one API-key session"
        );
    }

    /// ZCode campaign M12: a scenario `agentQuestion` is scripted, over the
    /// native transport, into ZCode's genuine `AskUserQuestion` call with
    /// Claude Code's input shape. Before ZCode had a question agent here the
    /// proxy dropped the question and played the post-answer step instead, so
    /// the real TUI never asked.
    #[test]
    fn question_tool_use_for_zcode_scripts_ask_user_question() {
        use ah_scenario_format::{AgentQuestionData, AnsweredBy, ExpectedAnswer, QuestionKind};
        use ah_scenario_format::{QuestionOption, QuestionSpec};

        let event = AgentQuestionData {
            answered_by: AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![QuestionSpec {
                id: Some("auth_method".into()),
                prompt: "Which auth method?".into(),
                header: Some("Auth".into()),
                kind: QuestionKind::SingleChoice,
                placeholder: None,
                options: Some(vec![
                    QuestionOption {
                        id: Some("jwt".into()),
                        label: "JWT".into(),
                        description: Some("Stateless".into()),
                        preview: None,
                        recommended: Some(true),
                    },
                    QuestionOption {
                        id: Some("session".into()),
                        label: "Sessions".into(),
                        description: Some("Server-side".into()),
                        preview: None,
                        recommended: None,
                    },
                ]),
                expected_answer: ExpectedAnswer {
                    option_ids: Some(vec!["jwt".into()]),
                    ..Default::default()
                },
            }],
        };
        let tool_use = question_tool_use_for(
            tool_profiles::AgentSoftware::Zcode,
            Some("0.18.0"),
            ah_scenario_format::agent_question::AgentMode::Default,
            ah_scenario_format::agent_question::QuestionTransport::Native,
            &event,
        )
        .expect("ZCode scripts AskUserQuestion natively");
        assert_eq!(tool_use.tool_name, "AskUserQuestion");
        let questions = tool_use.args.get("questions").expect("a questions argument");
        let first = &questions[0];
        assert_eq!(
            first["question"],
            serde_yaml::Value::from("Which auth method?")
        );
        assert_eq!(
            first["options"][0]["label"],
            serde_yaml::Value::from("JWT (Recommended)")
        );
        // ZCode has no ACP: the same question is not scripted over it.
        assert!(
            question_tool_use_for(
                tool_profiles::AgentSoftware::Zcode,
                Some("0.18.0"),
                ah_scenario_format::agent_question::AgentMode::Default,
                ah_scenario_format::agent_question::QuestionTransport::Acp,
                &event,
            )
            .is_none()
        );
    }

    /// Agent-Question-Automation M10: a scenario `agentQuestion` is scripted into
    /// a genuine Codex `request_user_input` tool call (single_choice, ids kept,
    /// per-option descriptions), matching the captured schema shape — not a
    /// `request_permission` and not a shape-collapse.
    #[test]
    fn question_tool_use_for_codex_scripts_request_user_input() {
        use ah_scenario_format::{AgentQuestionData, AnsweredBy, ExpectedAnswer, QuestionKind};
        use ah_scenario_format::{QuestionOption, QuestionSpec};

        let event = AgentQuestionData {
            answered_by: AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![QuestionSpec {
                id: Some("auth_method".into()),
                prompt: "Which auth method?".into(),
                header: Some("Auth".into()),
                kind: QuestionKind::SingleChoice,
                placeholder: None,
                options: Some(vec![
                    QuestionOption {
                        id: Some("jwt".into()),
                        label: "JWT".into(),
                        description: Some("Stateless".into()),
                        preview: None,
                        recommended: Some(true),
                    },
                    QuestionOption {
                        id: Some("session".into()),
                        label: "Sessions".into(),
                        description: Some("Server-side".into()),
                        preview: None,
                        recommended: None,
                    },
                ]),
                expected_answer: ExpectedAnswer {
                    option_ids: Some(vec!["jwt".into()]),
                    ..Default::default()
                },
            }],
        };

        let tool_use = question_tool_use_for(
            tool_profiles::AgentSoftware::Codex,
            None,
            ah_scenario_format::agent_question::AgentMode::Plan,
            ah_scenario_format::agent_question::QuestionTransport::Native,
            &event,
        )
        .expect("Codex scripts request_user_input");
        assert_eq!(tool_use.tool_name, "request_user_input");

        // The tool call maps through the same declared-tool path as any Codex
        // tool call, keeping the genuine tool name + questions payload.
        let profiles = tool_profiles::ToolProfiles::new();
        let call = profiles
            .map_tool_call_for_declared(
                tool_profiles::AgentSoftware::Codex,
                &tool_use.tool_name,
                &tool_use.args,
                tool_use.tool_call_id.as_deref(),
                &tool_profiles::DeclaredTools::default(),
            )
            .expect("request_user_input maps as a Codex tool call");
        assert_eq!(call.name, "request_user_input");

        // The emitted arguments JSON carries the captured schema shape.
        let args_json = serde_json::to_value(&call.args).expect("args to json");
        let q0 = &args_json["questions"][0];
        assert_eq!(q0["id"], "auth_method");
        assert_eq!(q0["question"], "Which auth method?");
        assert_eq!(q0["options"][0]["label"], "JWT (Recommended)");
        assert_eq!(q0["options"][0]["description"], "Stateless");
    }

    /// RA-Claude: a scenario `agentQuestion` for the real Claude CLI (native
    /// transport, DEFAULT mode — `AskUserQuestion` is not Plan-mode-gated) is
    /// scripted into a genuine `AskUserQuestion` tool call. This is the exact
    /// classification the mock proxy performs for the native-TUI Claude E2E; if
    /// this returns `None`, real Claude is never asked and the round-trip is a
    /// no-op.
    ///
    /// Driven at the `claude-code-default` pin, which is the build the
    /// native-TUI tests spawn and which has NO archive of its own — it resolves
    /// to the newest `AskUserQuestion` change point at or below it. The version
    /// still has to be a real CLI release: the tool is absent from the older
    /// `-acp` builds, which carry their own descriptor.
    #[test]
    fn question_tool_use_for_claude_cli_scripts_ask_user_question() {
        use ah_scenario_format::{AgentQuestionData, AnsweredBy, ExpectedAnswer, QuestionKind};
        use ah_scenario_format::{QuestionOption, QuestionSpec};

        let event = AgentQuestionData {
            answered_by: AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![QuestionSpec {
                id: Some("auth_method".into()),
                prompt: "Which authentication method should I implement?".into(),
                header: Some("Auth".into()),
                kind: QuestionKind::SingleChoice,
                placeholder: None,
                options: Some(vec![
                    QuestionOption {
                        id: Some("jwt".into()),
                        label: "JWT".into(),
                        description: Some("Stateless bearer tokens".into()),
                        preview: None,
                        recommended: Some(true),
                    },
                    QuestionOption {
                        id: Some("session".into()),
                        label: "Sessions".into(),
                        description: Some("Server-side session store".into()),
                        preview: None,
                        recommended: None,
                    },
                ]),
                expected_answer: ExpectedAnswer {
                    option_ids: Some(vec!["jwt".into()]),
                    ..Default::default()
                },
            }],
        };

        let tool_use = question_tool_use_for(
            tool_profiles::AgentSoftware::Claude,
            Some(claude_code_default_pin().as_str()),
            ah_scenario_format::agent_question::AgentMode::Default,
            ah_scenario_format::agent_question::QuestionTransport::Native,
            &event,
        )
        .expect("the pinned Claude CLI scripts AskUserQuestion in default mode over native");
        assert_eq!(tool_use.tool_name, "AskUserQuestion");

        // The emitted arguments carry the captured AskUserQuestion shape:
        // { questions: [ { question, header, multiSelect, options:[{label,description}] } ] }.
        let args_json = serde_json::to_value(&tool_use.args).expect("args to json");
        let q0 = &args_json["questions"][0];
        assert_eq!(
            q0["question"],
            "Which authentication method should I implement?"
        );
        assert_eq!(q0["multiSelect"], false);
        assert_eq!(q0["options"][0]["label"], "JWT (Recommended)");
        assert_eq!(q0["options"][0]["description"], "Stateless bearer tokens");
    }

    /// RA-Claude END-TO-END SERVING: the mock proxy, given the real
    /// `native_tui_ask_user_question.yaml` scenario and a prompt request from
    /// the PINNED Claude CLI, must SERVE an `AskUserQuestion` tool_use
    /// (stop_reason=tool_use) — not an empty `end_turn`. This is the full path
    /// (`process_request` → `find_response_for_user_input` →
    /// `collect_following_agent_actions` → `process_response_parts`), which
    /// drops the tool call if `AskUserQuestion` is missing from the claude-code
    /// valid-tools profile OR if the capability registry has no descriptor for
    /// the version on PATH. Without a served tool call, real Claude receives an
    /// empty turn and never renders the question, so the native-TUI round-trip
    /// is a silent no-op.
    #[tokio::test]
    async fn claude_cli_prompt_is_served_ask_user_question_tool_use() {
        let yaml = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/scenarios/e2e/native_tui_ask_user_question.yaml"),
        )
        .expect("read native_tui_ask_user_question.yaml");
        let scenario = parse_scenario(&yaml);

        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            claude_code_default_pin(),
            None,
        );

        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "claude-sonnet-4",
                "max_tokens": 1024,
                "messages": [{
                    "role": "user",
                    "content": "Add authentication to the API — pick the approach you think is best and ask me if unsure"
                }],
                "tools": [
                    {"name": "AskUserQuestion", "input_schema": {"type": "object"}},
                    {"name": "Bash", "input_schema": {"type": "object"}}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "claude-native-tui-prompt".to_string(),
            streaming: false,
        };

        let response = session
            .process_request(&request, &scenario)
            .await
            .expect("prompt request should play the scenario");
        let payload = serde_json::to_value(&response.payload).expect("payload to json");

        assert_eq!(
            payload["stop_reason"], "tool_use",
            "the prompt turn must be served as a tool_use (the AskUserQuestion), not end_turn; \
             got payload={payload}"
        );
        let tool_uses: Vec<&serde_json::Value> = payload["content"]
            .as_array()
            .map(|blocks| blocks.iter().filter(|b| b["type"] == "tool_use").collect())
            .unwrap_or_default();
        assert!(
            tool_uses.iter().any(|b| b["name"] == "AskUserQuestion"),
            "served content must contain an AskUserQuestion tool_use; got payload={payload}"
        );
    }

    /// A registry blind spot must FAIL, not skip. When the connected agent
    /// declares its genuine question tool on the wire but the registry has no
    /// descriptor for the version it reports, the scripted question used to be
    /// dropped in silence and the scenario proceeded as if it had never asked.
    /// The proxy now refuses the turn with a message naming the agent, version,
    /// declared tool and the refusing reason.
    #[tokio::test]
    async fn unmapped_version_that_declares_the_question_tool_fails_loudly() {
        let yaml = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/scenarios/e2e/native_tui_ask_user_question.yaml"),
        )
        .expect("read native_tui_ask_user_question.yaml");
        let scenario = parse_scenario(&yaml);

        // A Claude build BELOW the baseline change point: out of the rolling
        // window, no archive, no descriptor — exactly the shape the registry
        // used to produce for the version actually on PATH.
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            "1.0.0".to_string(),
            None,
        );
        assert!(
            ah_scenario_format::agent_question::capability_for(
                ah_scenario_format::agent_question::QuestionAgent::Claude,
                Some("1.0.0"),
            )
            .is_none(),
            "precondition: the probe version must genuinely have no descriptor"
        );

        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "claude-sonnet-4",
                "max_tokens": 1024,
                "messages": [{
                    "role": "user",
                    "content": "Add authentication to the API — pick the approach you think is best and ask me if unsure"
                }],
                "tools": [
                    {"name": "AskUserQuestion", "input_schema": {"type": "object"}},
                    {"name": "Bash", "input_schema": {"type": "object"}}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "claude-unmapped-version".to_string(),
            streaming: false,
        };

        let error = session
            .process_request(&request, &scenario)
            .await
            .expect_err("an unmapped version that declares the tool must not be skipped");
        let message = error.to_string();
        for expected in [
            "Claude Code",
            "1.0.0",
            "AskUserQuestion",
            "no capability descriptor",
        ] {
            assert!(
                message.contains(expected),
                "the failure must name {expected:?}; got: {message}"
            );
        }
    }

    /// The mirror case: the registry promises a tool the live build does not
    /// advertise. Scripting it anyway would hand the agent an unknown tool and
    /// surface the mistake as an opaque mid-turn rejection; worse, a wrong
    /// mapping is silent where a missing one at least fails closed. This is the
    /// guard that makes a cross-entrypoint mis-resolution impossible to miss —
    /// every committed Claude archive is an `sdk-cli` capture while the
    /// native-TUI path drives `cli`, and nothing on the version axis can tell
    /// those apart.
    #[tokio::test]
    async fn over_claimed_question_tool_the_build_does_not_declare_fails_loudly() {
        let yaml = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/scenarios/e2e/native_tui_ask_user_question.yaml"),
        )
        .expect("read native_tui_ask_user_question.yaml");
        let scenario = parse_scenario(&yaml);

        let pin = claude_code_default_pin();
        let mut session = ScenarioSession::new(
            "test-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            pin.clone(),
            None,
        );
        assert_eq!(
            ah_scenario_format::agent_question::capability_for(
                ah_scenario_format::agent_question::QuestionAgent::Claude,
                Some(pin.as_str()),
            )
            .and_then(|c| c.question_tool),
            Some("AskUserQuestion"),
            "precondition: the registry must CLAIM the tool for the pinned build"
        );

        let request = ProxyRequest {
            client_format: crate::converters::ApiFormat::Anthropic,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "model": "claude-sonnet-4",
                "max_tokens": 1024,
                "messages": [{
                    "role": "user",
                    "content": "Add authentication to the API — pick the approach you think is best and ask me if unsure"
                }],
                // A tool-bearing request WITHOUT AskUserQuestion: the shape an
                // SDK/print-mode build produces.
                "tools": [
                    {"name": "Bash", "input_schema": {"type": "object"}},
                    {"name": "Read", "input_schema": {"type": "object"}}
                ]
            }),
            headers: std::collections::HashMap::new(),
            request_id: "claude-over-claimed".to_string(),
            streaming: false,
        };

        let error = session
            .process_request(&request, &scenario)
            .await
            .expect_err("a promised tool the build does not declare must not be scripted");
        let message = error.to_string();
        for expected in ["Claude Code", pin.as_str(), "AskUserQuestion", "entrypoint"] {
            assert!(
                message.contains(expected),
                "the failure must name {expected:?}; got: {message}"
            );
        }
    }

    /// The counterpart: a genuinely INAPPLICABLE cell stays a silent skip.
    ///
    /// Codex declares `request_user_input` on the wire, but the tool is
    /// Plan-mode-only and this scenario drives no mode entry; an `-acp` build
    /// declares nothing and its descriptor says so. Both are modeled facts
    /// about the agent, not registry blind spots, so neither may be turned into
    /// a failure by the loud check.
    #[test]
    fn inapplicable_question_cells_stay_silent_skips() {
        let yaml = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/scenarios/e2e/native_tui_ask_user_question.yaml"),
        )
        .expect("read native_tui_ask_user_question.yaml");
        let scenario = parse_scenario(&yaml);

        // Codex outside Plan mode, with the tool genuinely declared.
        let mut codex = ScenarioSession::new(
            "codex-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "0.154.0".to_string(),
            None,
        );
        codex.declared_tools =
            tool_profiles::DeclaredTools::from_names(["request_user_input", "shell"]);
        assert!(
            codex.question_tool_use_for(&scenario, question_event(&scenario)).is_none(),
            "precondition: the cell must be invalid (plan-mode-only tool, default mode)"
        );
        codex
            .assert_scripted_questions_are_scriptable(&scenario)
            .expect("a plan-mode-gated tool outside plan mode is inapplicable, not a defect");

        // An ACP build with no question tool: the descriptor says so AND the
        // wire agrees, so there is nothing to contradict.
        let mut claude_acp = ScenarioSession::new(
            "claude-acp-session".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            "v0.16.1-acp".to_string(),
            None,
        );
        claude_acp.declared_tools = tool_profiles::DeclaredTools::from_names(["Bash", "Read"]);
        claude_acp
            .assert_scripted_questions_are_scriptable(&scenario)
            .expect("an ACP build with no question tool is inapplicable, not a defect");
    }

    /// The scenario's single `agentQuestion` payload.
    fn question_event(scenario: &Scenario) -> &ah_scenario_format::AgentQuestionData {
        scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question),
                _ => None,
            })
            .expect("the scenario scripts an agentQuestion")
    }

    /// An agent family with no genuine question tool (Copilot) is NOT scripted a
    /// substitute — `question_tool_use_for` returns `None` (no substitution).
    #[test]
    fn question_tool_use_for_unsupported_agent_is_none() {
        use ah_scenario_format::{AgentQuestionData, AnsweredBy, ExpectedAnswer, QuestionKind};
        use ah_scenario_format::{QuestionOption, QuestionSpec};
        let event = AgentQuestionData {
            answered_by: AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![QuestionSpec {
                id: Some("q".into()),
                prompt: "P?".into(),
                header: None,
                kind: QuestionKind::SingleChoice,
                placeholder: None,
                options: Some(vec![QuestionOption {
                    id: Some("a".into()),
                    label: "A".into(),
                    description: None,
                    preview: None,
                    recommended: None,
                }]),
                expected_answer: ExpectedAnswer {
                    option_ids: Some(vec!["a".into()]),
                    ..Default::default()
                },
            }],
        };
        assert!(
            question_tool_use_for(
                tool_profiles::AgentSoftware::Copilot,
                None,
                ah_scenario_format::agent_question::AgentMode::Default,
                ah_scenario_format::agent_question::QuestionTransport::Acp,
                &event,
            )
            .is_none()
        );
    }

    /// M10/M11 regression: Codex's genuine `request_user_input` exists in
    /// codex-core, but current `codex-acp` does not surface it over ACP. The
    /// proxy must not script that impossible live ACP cell as though the adapter
    /// could round-trip the question.
    #[test]
    fn question_tool_use_for_codex_acp_transport_blocker_is_none() {
        use ah_scenario_format::{AgentQuestionData, AnsweredBy, ExpectedAnswer, QuestionKind};
        use ah_scenario_format::{QuestionOption, QuestionSpec};

        let event = AgentQuestionData {
            answered_by: AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![QuestionSpec {
                id: Some("auth_method".into()),
                prompt: "Which auth method?".into(),
                header: Some("Auth".into()),
                kind: QuestionKind::SingleChoice,
                placeholder: None,
                options: Some(vec![QuestionOption {
                    id: Some("jwt".into()),
                    label: "JWT".into(),
                    description: Some("Stateless".into()),
                    preview: None,
                    recommended: Some(true),
                }]),
                expected_answer: ExpectedAnswer {
                    option_ids: Some(vec!["jwt".into()]),
                    ..Default::default()
                },
            }],
        };

        assert!(
            question_tool_use_for(
                tool_profiles::AgentSoftware::Codex,
                Some("v0.13.0-acp"),
                ah_scenario_format::agent_question::AgentMode::Plan,
                ah_scenario_format::agent_question::QuestionTransport::Acp,
                &event,
            )
            .is_none(),
            "codex-acp must not be scripted with a request_user_input cell it cannot surface"
        );
    }

    // ------------------------------------------------------------------
    // M20: the scenario format drives a full orchestration session.
    //
    // Three format gaps, each closed with a test that fails without the thing
    // it names: token usage as a DIRECTIVE rather than an assertion, a causal
    // barrier that composes across more than one level, and a role that matches
    // a dynamic sibling SET. Plus the guardrail that keeps ordinal matching from
    // coming back by omission.
    // ------------------------------------------------------------------

    /// Every `usage` object a response carries, wherever it sits.
    ///
    /// Collected structurally — payload and SSE alike — rather than per dialect,
    /// so a builder that grew a second `usage` block cannot quietly keep a
    /// hardcoded literal in it.
    fn usage_blocks(response: &ProxyResponse) -> Vec<JsonValue> {
        fn collect(value: &JsonValue, out: &mut Vec<JsonValue>) {
            match value {
                JsonValue::Array(items) => items.iter().for_each(|item| collect(item, out)),
                JsonValue::Object(map) => {
                    if let Some(usage) = map.get("usage").filter(|usage| usage.is_object()) {
                        out.push(usage.clone());
                    }
                    map.values().for_each(|nested| collect(nested, out));
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        collect(&response.payload, &mut out);
        if let Some(sse) = response.sse_data.as_deref() {
            for line in sse.lines() {
                let Some(data) = line.strip_prefix("data:").map(str::trim) else {
                    continue;
                };
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                if let Ok(event) = serde_json::from_str::<JsonValue>(data) {
                    collect(&event, &mut out);
                }
            }
        }
        out
    }

    /// Fail unless EVERY usage block reports exactly `(input, output, total)`.
    ///
    /// The three dialects spell the same two counts four different ways
    /// (`input_tokens` / `prompt_tokens`, `output_tokens` / `completion_tokens`),
    /// so each name is checked where it appears rather than one canonical one
    /// being trusted to stand for the rest.
    fn assert_usage_is(response: &ProxyResponse, expected: (u64, u64, u64), context: &str) {
        let blocks = usage_blocks(response);
        assert!(
            !blocks.is_empty(),
            "{context}: the response carried no usage block at all: {response:#?}"
        );
        for block in &blocks {
            let read = |name: &str| block.get(name).and_then(JsonValue::as_u64);
            for name in ["input_tokens", "prompt_tokens"] {
                if let Some(actual) = read(name) {
                    assert_eq!(actual, expected.0, "{context}: {name} in {block}");
                }
            }
            for name in ["output_tokens", "completion_tokens"] {
                if let Some(actual) = read(name) {
                    assert_eq!(actual, expected.1, "{context}: {name} in {block}");
                }
            }
            if let Some(actual) = read("total_tokens") {
                assert_eq!(actual, expected.2, "{context}: total_tokens in {block}");
            }
        }
    }

    /// A one-turn request in `format`, carrying `prompt` as the user's words.
    fn user_request(
        format: crate::converters::ApiFormat,
        prompt: &str,
        streaming: bool,
    ) -> ProxyRequest {
        let payload = match format {
            crate::converters::ApiFormat::Anthropic => serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{"type": "text", "text": prompt}]
                }]
            }),
            crate::converters::ApiFormat::OpenAI => serde_json::json!({
                "messages": [{"role": "user", "content": prompt}]
            }),
            crate::converters::ApiFormat::OpenAIResponses => serde_json::json!({
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": prompt}]
                }]
            }),
        };
        ProxyRequest {
            client_format: format,
            mode: crate::proxy::ProxyMode::Scenario,
            payload,
            headers: HashMap::new(),
            request_id: format!("usage-{prompt}-{streaming}"),
            streaming,
        }
    }

    const EVERY_BACKEND_STYLE: [crate::converters::ApiFormat; 3] = [
        crate::converters::ApiFormat::Anthropic,
        crate::converters::ApiFormat::OpenAI,
        crate::converters::ApiFormat::OpenAIResponses,
    ];

    /// A scenario can say what a turn COST, and the mocked provider reports
    /// exactly that — in every dialect it speaks, streaming and not.
    ///
    /// This is the gap that blocks every budget test. `TokenUsage` existed only
    /// as something the agent was expected to REPORT, while the `usage` the
    /// proxy emitted was a hardcoded literal, so no scenario could drive a task
    /// to a ceiling at all.
    #[tokio::test]
    async fn a_scripted_turn_reports_its_own_token_usage_in_every_backend_style() {
        let mut log =
            TestLog::new("a_scripted_turn_reports_its_own_token_usage_in_every_backend_style");
        let source = r#"
name: scripted_usage
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Summarise the whole repository"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "That was expensive."
      - usage:
          inputTokens: 41000
          outputTokens: 850
"#;
        for format in EVERY_BACKEND_STYLE {
            for streaming in [false, true] {
                let scenario = parse_scenario(source);
                let mut session = ScenarioSession::new(
                    format!("usage-{format:?}-{streaming}"),
                    Arc::new(tool_profiles::ToolProfiles::new()),
                    tool_profiles::AgentSoftware::Claude,
                    "test".to_string(),
                    None,
                );
                let request = user_request(format, "Summarise the whole repository", streaming);
                let response = session
                    .process_request(&request, &scenario)
                    .await
                    .expect("the scripted turn is served");
                log.record(&format!("{format:?} streaming={streaming}"), &response);
                assert_usage_is(
                    &response,
                    (41000, 850, 41850),
                    &format!("{format:?} streaming={streaming}"),
                );
            }
        }
    }

    /// A turn that says nothing about its cost still carries the numbers the
    /// proxy has always sent.
    ///
    /// Every scenario in the repository predates the directive, and a default
    /// that moved would change what those scenarios put on the wire.
    #[tokio::test]
    async fn an_unscripted_turn_keeps_the_usage_the_proxy_always_sent() {
        let mut log = TestLog::new("an_unscripted_turn_keeps_the_usage_the_proxy_always_sent");
        let source = r#"
name: unscripted_usage
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Say something cheap"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Something cheap."
"#;
        for format in EVERY_BACKEND_STYLE {
            let scenario = parse_scenario(source);
            let mut session = ScenarioSession::new(
                format!("default-usage-{format:?}"),
                Arc::new(tool_profiles::ToolProfiles::new()),
                tool_profiles::AgentSoftware::Claude,
                "test".to_string(),
                None,
            );
            let request = user_request(format, "Say something cheap", false);
            let response = session
                .process_request(&request, &scenario)
                .await
                .expect("the unscripted turn is served");
            log.record(&format!("{format:?} default"), &response);
            assert_usage_is(&response, (100, 50, 150), &format!("{format:?} default"));
        }
    }

    /// EP14: a turn's scripted prompt-cache reads and writes reach every
    /// dialect in that dialect's own convention, streaming and not, and the
    /// shared normaliser reads back exactly the scripted billing categories.
    #[tokio::test]
    async fn a_scripted_turn_reports_its_cache_usage_in_every_backend_style() {
        let mut log =
            TestLog::new("a_scripted_turn_reports_its_cache_usage_in_every_backend_style");
        let source = r#"
name: scripted_cache_usage
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Reuse the cached repository summary"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Cheap, mostly cached."
      - usage:
          inputTokens: 40
          outputTokens: 9
          cacheReadTokens: 7000
          cacheWrite5mTokens: 300
          cacheWrite1hTokens: 200
"#;
        for format in EVERY_BACKEND_STYLE {
            for streaming in [false, true] {
                let scenario = parse_scenario(source);
                let mut session = ScenarioSession::new(
                    format!("cache-usage-{format:?}-{streaming}"),
                    Arc::new(tool_profiles::ToolProfiles::new()),
                    tool_profiles::AgentSoftware::Claude,
                    "test".to_string(),
                    None,
                );
                let request =
                    user_request(format, "Reuse the cached repository summary", streaming);
                let response = session
                    .process_request(&request, &scenario)
                    .await
                    .expect("the scripted turn is served");
                log.record(&format!("{format:?} streaming={streaming}"), &response);
                let body = match response.sse_data.as_deref() {
                    Some(sse) => sse.as_bytes().to_vec(),
                    None => serde_json::to_vec(&response.payload).expect("payload json"),
                };
                let (dialect, writes_by_tier) = match format {
                    crate::converters::ApiFormat::Anthropic => {
                        (ah_llm_cost::UsageDialect::AnthropicMessages, true)
                    }
                    crate::converters::ApiFormat::OpenAI => {
                        (ah_llm_cost::UsageDialect::OpenAiChatCompletions, false)
                    }
                    crate::converters::ApiFormat::OpenAIResponses => {
                        (ah_llm_cost::UsageDialect::OpenAiResponses, false)
                    }
                };
                let usage = ah_llm_cost::response_usage(&body).expect("a usage object");
                let typed = ah_llm_cost::normalize_usage(
                    dialect,
                    &usage,
                    ah_domain_types::TokenUsageSource::ProxyResponse,
                );
                let breakdown = ah_llm_cost::UsageBreakdown::from_usage(&typed);
                let context = format!("{format:?} streaming={streaming}: {usage}");
                assert_eq!(breakdown.uncached_input, 40, "{context}");
                assert_eq!(breakdown.cache_read, 7000, "{context}");
                assert_eq!(breakdown.output, 9, "{context}");
                if writes_by_tier {
                    assert_eq!(
                        (breakdown.cache_write_5m, breakdown.cache_write_1h),
                        (300, 200),
                        "{context}"
                    );
                } else {
                    assert_eq!(breakdown.cache_write_default, 500, "{context}");
                }
            }
        }
    }

    /// A total the scenario states is the total that is reported, even when it
    /// is not the sum — which is what a provider counting cache reads does.
    #[tokio::test]
    async fn a_stated_total_is_reported_rather_than_recomputed() {
        let mut log = TestLog::new("a_stated_total_is_reported_rather_than_recomputed");
        let scenario = parse_scenario(
            r#"
name: stated_total
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Read the cache"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Read."
      - usage:
          inputTokens: 10
          outputTokens: 20
          totalTokens: 9999
"#,
        );
        let mut session = ScenarioSession::new(
            "stated-total".to_string(),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Claude,
            "test".to_string(),
            None,
        );
        let response = session
            .process_request(
                &user_request(
                    crate::converters::ApiFormat::OpenAI,
                    "Read the cache",
                    false,
                ),
                &scenario,
            )
            .await
            .expect("the scripted turn is served");
        log.record("stated total", &response);
        assert_usage_is(&response, (10, 20, 9999), "stated total");
    }

    /// A role that says nothing about how requests reach it is refused at LOAD,
    /// and the message names it.
    ///
    /// Not a style rule. A role matched by no predicate can only be reached by
    /// arrival order, and under fan-out arrival order is undefined — it passes
    /// on the author's machine and flakes in CI, where the fix is usually a
    /// retry rather than a predicate.
    #[test]
    fn a_role_with_no_content_predicate_is_refused_at_load_and_named() {
        let mut log = TestLog::new("a_role_with_no_content_predicate_is_refused_at_load_and_named");
        let scenario = parse_scenario(
            r#"
name: silent_role
server:
  roles:
    implementation:
      promptContains: 'implement milestone'
    reviewer:
      llmApiStyle: anthropic
timeline: []
"#,
        );
        let error = ScenarioPlayer::validate_scenario(&scenario)
            .expect_err("a role with no predicate must be refused");
        let message = error.to_string();
        log.record("refusal", &message);
        assert!(
            message.contains("\"reviewer\""),
            "the refusal must name the offending role: {message}"
        );
        assert!(
            !message.contains("\"implementation\""),
            "a role that DOES declare a predicate must not be blamed: {message}"
        );
        assert!(
            message.contains("promptContains"),
            "the refusal must say what to add: {message}"
        );

        // …and the two explicit non-content routes are accepted, so the rule is
        // "say how you are matched", not "content or nothing".
        for declaration in [
            "matchApiKey: true",
            "matchHeader:\n        name: x-role\n        value: reviewer",
            "promptExcludes: 'implement milestone'",
        ] {
            let scenario = parse_scenario(&format!(
                r#"
name: routed_role
server:
  roles:
    reviewer:
      {declaration}
timeline: []
"#
            ));
            ScenarioPlayer::validate_scenario(&scenario).unwrap_or_else(|error| {
                panic!("`{declaration}` should be an accepted routing declaration: {error}")
            });
        }
    }

    /// One role definition answers a dynamic sibling SET, and each sibling gets
    /// its own playback cursor.
    ///
    /// `pipeline` over N milestones produces N structurally identical nodes
    /// differing only by an interpolated id. Enumerating them by hand is
    /// tolerable, but it also hardcodes the fan-out width into the fixture — and
    /// a test whose width comes from the fixture proves the fixture, not the
    /// pipeline. So the same role definition is driven here at two DIFFERENT
    /// widths without being edited.
    #[tokio::test]
    async fn one_role_definition_serves_a_sibling_set_whose_width_comes_from_the_input() {
        let mut log = TestLog::new(
            "one_role_definition_serves_a_sibling_set_whose_width_comes_from_the_input",
        );
        // ONE role, ONE pair of scripted turns. Nothing here counts siblings.
        let source = r#"
name: dynamic_siblings
server:
  roles:
    implementation:
      promptContains: 'Implement milestone ${match:id} of the plan'
timeline:
  - role: implementation
    userInputs:
      - relativeTime: 0
        input: 'Implement milestone'
  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Started ${match:id}.'
  - role: implementation
    userInputs:
      - relativeTime: 0
        input: 'Implement milestone'
  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Finished ${match:id}.'
"#;

        // The widths are the INPUT, and the only thing that changes between the
        // two runs.
        for width in [3usize, 5usize] {
            let mut player = make_player();
            player.scenarios.push(ScenarioRecord {
                scenario: parse_scenario(source),
                path: PathBuf::from("dynamic-siblings.yaml"),
            });
            ScenarioPlayer::validate_scenario(&player.scenarios[0].scenario)
                .expect("a pattern role is a valid role");

            let milestones: Vec<String> = (1..=width).map(|index| format!("M{index}")).collect();
            // Interleaved rather than sibling-by-sibling: under fan-out the
            // requests arrive in no fixed order, and a per-sibling cursor that
            // was really a shared one would answer the wrong turn here.
            let mut said: HashMap<String, Vec<String>> = HashMap::new();
            for round in 0..2 {
                for milestone in &milestones {
                    let request = ProxyRequest {
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            "Bearer test-key-main_agent".to_string(),
                        )]),
                        request_id: format!("{milestone}-round-{round}"),
                        ..user_request(
                            crate::converters::ApiFormat::OpenAI,
                            &format!("Implement milestone {milestone} of the plan"),
                            false,
                        )
                    };
                    let response =
                        player.play_request(&request).await.expect("each sibling is answered");
                    let text = serde_json::to_string(&response.payload).expect("serialize");
                    said.entry(milestone.clone()).or_default().push(text);
                }
            }
            log.record(&format!("width {width}"), &said);

            // Each sibling walked its OWN cursor: turn one then turn two, with
            // its own id in each.
            for milestone in &milestones {
                let turns = &said[milestone];
                assert_eq!(turns.len(), 2);
                assert!(
                    turns[0].contains(&format!("Started {milestone}.")),
                    "{milestone} round 1: {}",
                    turns[0]
                );
                assert!(
                    turns[1].contains(&format!("Finished {milestone}.")),
                    "{milestone} round 2 must come from {milestone}'s own cursor, not from a \
                     sibling's: {}",
                    turns[1]
                );
            }

            // The width the run produced is the width the input asked for —
            // read off the sessions the player actually opened, so a fixture
            // that had quietly fixed the fan-out would fail here.
            let instances: HashSet<String> = player
                .active_sessions
                .values()
                .filter_map(|session| session.role.clone())
                .filter(|role| role_base_name(role) == "implementation")
                .collect();
            assert_eq!(
                instances.len(),
                width,
                "one role definition must produce one instance per sibling in the INPUT: \
                 {instances:?}"
            );
            for milestone in &milestones {
                assert!(
                    instances.contains(&format!("implementation#id={milestone}")),
                    "{milestone} has no instance of its own: {instances:?}"
                );
            }
        }
    }

    /// A capture the role's predicate does not declare is an ERROR.
    ///
    /// The same reasoning as `${prompt_between:…}`: a typo that quietly writes
    /// the literal text into a file the loop then reads is a failure with no
    /// explanation attached.
    #[tokio::test]
    async fn a_response_naming_an_undeclared_capture_fails_loudly() {
        let mut log = TestLog::new("a_response_naming_an_undeclared_capture_fails_loudly");
        let scenario = parse_scenario(
            r#"
name: undeclared_capture
server:
  roles:
    implementation:
      promptContains: 'Implement milestone ${match:id} of the plan'
timeline:
  - role: implementation
    userInputs:
      - relativeTime: 0
        input: 'Implement milestone'
  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Started ${match:milestone}.'
"#,
        );
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("undeclared-capture.yaml"),
        });
        let request = ProxyRequest {
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer test-key-main_agent".to_string(),
            )]),
            ..user_request(
                crate::converters::ApiFormat::OpenAI,
                "Implement milestone M1 of the plan",
                false,
            )
        };
        let error = player
            .play_request(&request)
            .await
            .expect_err("an undeclared capture must not be substituted silently");
        let message = error.to_string();
        log.record("authoring error", &message);
        assert!(message.contains("milestone"), "{message}");
        assert!(message.contains("no `${match:"), "{message}");
    }

    /// Whether the barrier composes is a QUESTION, so it is asked twice.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Barrier {
        Declared,
        Absent,
    }

    /// The four-level program-mode topology: manager → program → node →
    /// reviewer, with a causal barrier at each hop.
    ///
    /// `${barrier}` is either the two lines that declare the hop or nothing at
    /// all, so the two runs differ ONLY by the barrier — which is what makes the
    /// negative half evidence rather than a different test.
    fn four_level_scenario(barrier: Barrier) -> String {
        let hop = |trigger: &str, parent: &str| match barrier {
            Barrier::Declared => format!(
                "      parentWaitsForTerminalAfterTool: {trigger}\n      parentRole: {parent}\n"
            ),
            Barrier::Absent => String::new(),
        };
        format!(
            r#"
name: four_level_rollout
server:
  roles:
    manager:
      matchApiKey: true
    program:
      promptContains: 'You are the authored program'
{program_hop}    node:
      promptContains: 'You are a graph node'
{node_hop}    reviewer:
      promptContains: 'You are a reviewer'
{reviewer_hop}timeline:
  - role: manager
    agentToolUse:
      toolName: task
      toolCallId: manager-spawns-program
      args: {{ task_name: program }}
  - role: program
    agentToolUse:
      toolName: task
      toolCallId: program-spawns-node
      args: {{ task_name: node }}
  - role: program
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'program terminal'
  - role: program
    complete: true
  - role: node
    agentToolUse:
      toolName: task
      toolCallId: node-spawns-reviewer
      args: {{ task_name: reviewer }}
  - role: node
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'node terminal'
  - role: node
    complete: true
  - role: reviewer
    llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'reviewer terminal'
  - role: reviewer
    complete: true
"#,
            program_hop = hop("manager-spawns-program", "manager"),
            node_hop = hop("program-spawns-node", "program"),
            reviewer_hop = hop("node-spawns-reviewer", "node"),
        )
    }

    /// A request from `role` carrying the tool result named by `trigger`.
    fn spawn_result_request(role: &str, trigger: &str) -> ProxyRequest {
        ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({
                "input": [{
                    "type": "function_call_output",
                    "call_id": trigger,
                    "output": {"agent_id": "spawned"}
                }]
            }),
            headers: HashMap::from([
                (
                    "authorization".to_string(),
                    "Bearer test-key-main_agent".to_string(),
                ),
                ("x-ah-e2e-role".to_string(), role.to_string()),
            ]),
            request_id: format!("{role}-collects-{trigger}"),
            streaming: false,
        }
    }

    /// A terminal, tool-free response from `role`, and the request that carries
    /// it, so the player can see the role reach its end.
    fn terminal_turn(role: &str, prompt: &str) -> (ProxyRequest, ProxyResponse) {
        let request = ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: crate::proxy::ProxyMode::Scenario,
            payload: serde_json::json!({}),
            headers: HashMap::from([
                (
                    "authorization".to_string(),
                    "Bearer test-key-main_agent".to_string(),
                ),
                ("x-scenario-prompt".to_string(), prompt.to_string()),
            ]),
            request_id: format!("{role}-terminal"),
            streaming: false,
        };
        let response = ProxyResponse::with_defaults(
            200,
            serde_json::json!({
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": format!("{role} terminal")}]
                }]
            }),
            HashMap::new(),
            None,
        );
        (request, response)
    }

    /// Seed a role's session at the index where its scripted turns are done, so
    /// its next tool-free response is genuinely its terminal one.
    fn seed_role_session(player: &mut ScenarioPlayer, role: &str, at_index: usize) {
        let mut session = ScenarioSession::new(
            format!("test-key-main_agent::{role}"),
            Arc::new(tool_profiles::ToolProfiles::new()),
            tool_profiles::AgentSoftware::Codex,
            "test".to_string(),
            None,
        );
        session.role = Some(role.to_string());
        session.scenario_started = true;
        session.current_event_index = at_index;
        player.active_sessions.insert(
            scenario_session_key("test-key-main_agent", Some(role)),
            session,
        );
    }

    /// The barrier composes across MORE THAN ONE level: a grandparent waits on a
    /// grandchild through an intermediate role.
    ///
    /// Program mode is manager → authored program → graph nodes → sub-sessions,
    /// which is four levels with fan-out at the third and the fourth. The
    /// barrier was demonstrated for ONE parent and its children, and whether it
    /// composes transitively was unverified — so it is established here by a
    /// test that fails without it (see the sibling test below), not by reading
    /// the implementation and concluding it probably works.
    #[tokio::test]
    async fn the_causal_barrier_composes_across_four_levels() {
        let mut log = TestLog::new("the_causal_barrier_composes_across_four_levels");
        let scenario = parse_scenario(&four_level_scenario(Barrier::Declared));
        ScenarioPlayer::validate_scenario(&scenario)
            .expect("a multi-level barrier is a valid configuration");
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("four-level.yaml"),
        });
        // `program` is done after its `complete`, `node` after its own, and
        // `reviewer` after its own — the indexes their cursors reach once their
        // scripted turns are played out.
        seed_role_session(&mut player, "program", 4);
        seed_role_session(&mut player, "node", 7);
        seed_role_session(&mut player, "reviewer", 9);

        // Every parent's collecting request arrives FIRST — before any child has
        // answered — which is the arrival order a real fan-out produces and the
        // one an ordinal match gets wrong.
        let manager_gate = player
            .parent_wait_for_child_terminal_handle(&spawn_result_request(
                "manager",
                "manager-spawns-program",
            ))
            .expect("the manager's collect selects the program's gate");
        let program_gate = player
            .parent_wait_for_child_terminal_handle(&spawn_result_request(
                "program",
                "program-spawns-node",
            ))
            .expect("the program's collect selects the node's gate");
        let node_gate = player
            .parent_wait_for_child_terminal_handle(&spawn_result_request(
                "node",
                "node-spawns-reviewer",
            ))
            .expect("the node's collect selects the reviewer's gate");
        assert_eq!(manager_gate.role_name, "program");
        assert_eq!(program_gate.role_name, "node");
        assert_eq!(node_gate.role_name, "reviewer");

        let mut waiting: Vec<_> = [
            ("manager", manager_gate),
            ("program", program_gate),
            ("node", node_gate),
        ]
        .into_iter()
        .map(|(name, gate)| {
            (
                name,
                tokio::spawn(async move {
                    gate.wait_for_terminal_ready(std::time::Duration::from_secs(5)).await
                }),
            )
        })
        .collect();
        tokio::task::yield_now().await;
        for (name, waiter) in &waiting {
            assert!(
                !waiter.is_finished(),
                "{name} must wait: no level of the rollout has reached terminal yet"
            );
        }

        // The GRANDCHILD answers first, which releases exactly one level.
        let (reviewer_request, reviewer_response) = terminal_turn("reviewer", "You are a reviewer");
        player.request_post_response_hold_handle(&reviewer_request, &reviewer_response);
        tokio::task::yield_now().await;
        log.record("after the reviewer terminal", &waiting.len());
        let node_waiter = waiting.pop().expect("the node's waiter");
        assert_eq!(node_waiter.0, "node");
        tokio::time::timeout(std::time::Duration::from_secs(1), node_waiter.1)
            .await
            .expect("the reviewer's terminal must release the node")
            .expect("waiter must not panic")
            .expect("the node's gate must open");
        for (name, waiter) in &waiting {
            assert!(
                !waiter.is_finished(),
                "{name} is TWO levels up and must still be waiting: releasing it here would mean \
                 the barrier does not compose, only that something finished"
            );
        }

        // …then the node, which releases the program, and only then the manager.
        let (node_request, node_response) = terminal_turn("node", "You are a graph node");
        player.request_post_response_hold_handle(&node_request, &node_response);
        tokio::task::yield_now().await;
        let program_waiter = waiting.pop().expect("the program's waiter");
        assert_eq!(program_waiter.0, "program");
        tokio::time::timeout(std::time::Duration::from_secs(1), program_waiter.1)
            .await
            .expect("the node's terminal must release the program")
            .expect("waiter must not panic")
            .expect("the program's gate must open");
        let manager_waiter = waiting.pop().expect("the manager's waiter");
        assert_eq!(manager_waiter.0, "manager");
        assert!(
            !manager_waiter.1.is_finished(),
            "the manager must still be waiting on the program, which has not answered yet"
        );

        let (program_request, program_response) =
            terminal_turn("program", "You are the authored program");
        player.request_post_response_hold_handle(&program_request, &program_response);
        tokio::time::timeout(std::time::Duration::from_secs(1), manager_waiter.1)
            .await
            .expect("the program's terminal must release the manager")
            .expect("waiter must not panic")
            .expect("the manager's gate must open");
    }

    /// The SAME rollout, with the barrier taken out: nothing waits.
    ///
    /// The passing half above cannot distinguish a real barrier from a lucky
    /// scheduler on its own — this is the half that does. With the two
    /// `parentWaitsForTerminalAfterTool` / `parentRole` pairs removed and
    /// nothing else changed, every collecting request is served immediately,
    /// before the child it is collecting has produced a single response.
    #[tokio::test]
    async fn without_the_barrier_no_level_of_the_rollout_waits_for_its_child() {
        let mut log =
            TestLog::new("without_the_barrier_no_level_of_the_rollout_waits_for_its_child");
        let scenario = parse_scenario(&four_level_scenario(Barrier::Absent));
        log.record("unbarriered scenario", &scenario);
        ScenarioPlayer::validate_scenario(&scenario)
            .expect("the scenario is otherwise identical and still valid");
        let mut player = make_player();
        player.scenarios.push(ScenarioRecord {
            scenario,
            path: PathBuf::from("four-level-unbarriered.yaml"),
        });
        seed_role_session(&mut player, "program", 4);
        seed_role_session(&mut player, "node", 7);
        seed_role_session(&mut player, "reviewer", 9);

        for (role, trigger) in [
            ("manager", "manager-spawns-program"),
            ("program", "program-spawns-node"),
            ("node", "node-spawns-reviewer"),
        ] {
            assert!(
                player
                    .parent_wait_for_child_terminal_handle(&spawn_result_request(role, trigger))
                    .is_none(),
                "`{role}` collected `{trigger}` without waiting for the child it spawned. That is \
                 the failure the four-level test above exists to exclude: with the barrier \
                 declared the same request is held, so a green run there is the barrier and not \
                 the scheduler"
            );
        }
    }

    /// A barrier over a dynamic sibling set is REFUSED rather than shared.
    ///
    /// One gate between a parent and N siblings would release on whichever
    /// sibling happened to answer first — arrival order wearing a causal
    /// barrier's clothes, which is exactly what the barrier exists to replace.
    #[test]
    fn a_barrier_cannot_be_declared_on_a_role_that_matches_a_set() {
        let mut log = TestLog::new("a_barrier_cannot_be_declared_on_a_role_that_matches_a_set");
        let scenario = parse_scenario(
            r#"
name: patterned_barrier
server:
  roles:
    manager:
      matchApiKey: true
    node:
      promptContains: 'node for milestone ${match:id}'
      parentWaitsForTerminalAfterTool: manager-spawns-node
      parentRole: manager
timeline:
  - role: manager
    agentToolUse:
      toolName: task
      toolCallId: manager-spawns-node
      args: {}
"#,
        );
        let error = ScenarioPlayer::validate_scenario(&scenario)
            .expect_err("a barrier on a pattern role must be refused");
        let message = error.to_string();
        log.record("refusal", &message);
        assert!(message.contains("\"node\""), "{message}");
        assert!(message.contains("one child rollout"), "{message}");
    }
}
