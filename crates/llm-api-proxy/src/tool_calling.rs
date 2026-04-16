// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prompt-engineered tool calling for the browser backend.
//!
//! When the LLM API proxy routes requests through a browser UI (Claude.ai,
//! ChatGPT, Gemini, etc.), there is no native function-calling API. This
//! module bridges the gap by:
//!
//! 1. Injecting tool definitions into the prompt as structured XML
//! 2. Instructing the model to emit tool calls in a parseable XML format
//! 3. Defensively parsing tool calls from the model's text response
//! 4. Formatting parsed tool calls back into OpenAI/Anthropic API format
//!
//! The protocol uses XML tags because:
//! - All major LLMs (Claude, GPT-4, Gemini) handle XML well
//! - XML is unambiguous to parse even with malformed content
//! - Claude was specifically trained on XML-structured prompts
//! - XML tags are unlikely to appear in normal prose responses

use crate::converters::ApiFormat;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

// ============================================================================
// Prompt Construction
// ============================================================================

/// Build the full prompt text to send to the browser UI, incorporating
/// the conversation history, system message, tool definitions, and any
/// tool results from previous turns.
///
/// Returns `None` if the request has no tools — in that case, use the
/// simple prompt extraction path instead.
pub fn build_tool_augmented_prompt(payload: &Value, format: ApiFormat) -> Option<String> {
    let tools = extract_tool_definitions(payload, format);
    if tools.is_empty() {
        return None;
    }

    let mut prompt = String::new();

    // System message
    if let Some(system) = extract_system_message(payload, format) {
        prompt.push_str(&system);
        prompt.push_str("\n\n");
    }

    // Tool definitions block
    prompt.push_str(&format_tool_definitions(&tools));
    prompt.push_str("\n\n");

    // Conversation history (all messages except system)
    let messages = extract_conversation_messages(payload, format);
    for msg in &messages {
        prompt.push_str(&format_message(msg));
        prompt.push('\n');
    }

    Some(prompt)
}

/// Extract tool definitions from the request payload.
fn extract_tool_definitions(payload: &Value, format: ApiFormat) -> Vec<ToolDef> {
    let tools_array = match payload.get("tools").and_then(|t| t.as_array()) {
        Some(arr) => arr,
        None => return vec![],
    };

    tools_array
        .iter()
        .filter_map(|tool| match format {
            ApiFormat::Anthropic => {
                // Anthropic: { name, description, input_schema }
                let name = tool.get("name")?.as_str()?.to_string();
                let description =
                    tool.get("description").and_then(|d| d.as_str()).map(|s| s.to_string());
                let parameters = tool
                    .get("input_schema")
                    .cloned()
                    .unwrap_or(Value::Object(serde_json::Map::new()));
                Some(ToolDef {
                    name,
                    description,
                    parameters,
                })
            }
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                // OpenAI: { type: "function", function: { name, description, parameters } }
                let func = tool.get("function").or(Some(tool));
                let func = func?;
                let name = func.get("name")?.as_str()?.to_string();
                let description =
                    func.get("description").and_then(|d| d.as_str()).map(|s| s.to_string());
                let parameters = func
                    .get("parameters")
                    .cloned()
                    .unwrap_or(Value::Object(serde_json::Map::new()));
                Some(ToolDef {
                    name,
                    description,
                    parameters,
                })
            }
        })
        .collect()
}

/// Extract the system message from the payload.
fn extract_system_message(payload: &Value, format: ApiFormat) -> Option<String> {
    match format {
        ApiFormat::Anthropic => {
            // Anthropic: top-level "system" field (string or array of content blocks)
            if let Some(system) = payload.get("system") {
                if let Some(text) = system.as_str() {
                    return Some(text.to_string());
                }
                if let Some(blocks) = system.as_array() {
                    let texts: Vec<&str> = blocks
                        .iter()
                        .filter_map(|b| {
                            if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                                b.get("text").and_then(|t| t.as_str())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !texts.is_empty() {
                        return Some(texts.join("\n"));
                    }
                }
            }
            None
        }
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
            // OpenAI: first message with role "system" or "developer"
            if let Some(messages) = payload.get("messages").and_then(|m| m.as_array()) {
                for msg in messages {
                    let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
                    if role == "system" || role == "developer" {
                        if let Some(content) = msg.get("content").and_then(|c| c.as_str()) {
                            return Some(content.to_string());
                        }
                    }
                }
            }
            None
        }
    }
}

/// A message in the conversation.
struct ConversationMessage {
    role: String,
    content: String,
}

/// Extract all non-system messages from the conversation.
fn extract_conversation_messages(payload: &Value, format: ApiFormat) -> Vec<ConversationMessage> {
    let messages = match payload.get("messages").and_then(|m| m.as_array()) {
        Some(arr) => arr,
        None => return vec![],
    };

    messages
        .iter()
        .filter_map(|msg| {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");

            // Skip system messages (handled separately)
            if role == "system" || role == "developer" {
                return None;
            }

            let content = extract_single_message_content(msg, format);
            if content.is_empty() {
                return None;
            }

            Some(ConversationMessage {
                role: role.to_string(),
                content,
            })
        })
        .collect()
}

/// Extract text content from a single message, handling both string content
/// and content block arrays. Also handles tool_use and tool_result messages.
///
/// Public for use by the browser backend's delta computation.
pub fn extract_single_message_content(msg: &Value, format: ApiFormat) -> String {
    let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");

    match format {
        ApiFormat::Anthropic => {
            // Handle tool result messages (role: "user" with tool_result content blocks)
            if let Some(blocks) = msg.get("content").and_then(|c| c.as_array()) {
                let mut parts = Vec::new();
                for block in blocks {
                    let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match block_type {
                        "text" => {
                            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                parts.push(text.to_string());
                            }
                        }
                        "tool_use" => {
                            // Previous assistant tool call — format as XML so the model
                            // sees its own prior tool call in the format we taught it
                            let name =
                                block.get("name").and_then(|n| n.as_str()).unwrap_or("unknown");
                            let id = block.get("id").and_then(|i| i.as_str()).unwrap_or("unknown");
                            let input = block
                                .get("input")
                                .map(|i| serde_json::to_string(i).unwrap_or_default())
                                .unwrap_or_default();
                            parts.push(format!(
                                "<tool_call>\n<tool_name>{name}</tool_name>\n<call_id>{id}</call_id>\n<arguments>{input}</arguments>\n</tool_call>"
                            ));
                        }
                        "tool_result" => {
                            let call_id = block
                                .get("tool_use_id")
                                .and_then(|i| i.as_str())
                                .unwrap_or("unknown");
                            let content = block
                                .get("content")
                                .and_then(|c| {
                                    // Can be string or array of content blocks
                                    if let Some(s) = c.as_str() {
                                        Some(s.to_string())
                                    } else if let Some(arr) = c.as_array() {
                                        Some(
                                            arr.iter()
                                                .filter_map(|b| {
                                                    b.get("text").and_then(|t| t.as_str())
                                                })
                                                .collect::<Vec<_>>()
                                                .join("\n"),
                                        )
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or_default();
                            let is_error =
                                block.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
                            parts.push(format!(
                                "<tool_result>\n<call_id>{call_id}</call_id>\n<status>{}</status>\n<output>{content}</output>\n</tool_result>",
                                if is_error { "error" } else { "success" }
                            ));
                        }
                        _ => {}
                    }
                }
                return parts.join("\n");
            }
            // Simple string content
            msg.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string()
        }
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
            // Handle tool call messages (assistant with tool_calls)
            if role == "assistant" {
                if let Some(tool_calls) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                    let mut parts = Vec::new();
                    // Include text content if present
                    if let Some(text) = msg.get("content").and_then(|c| c.as_str()) {
                        if !text.is_empty() {
                            parts.push(text.to_string());
                        }
                    }
                    for tc in tool_calls {
                        let id = tc.get("id").and_then(|i| i.as_str()).unwrap_or("unknown");
                        let func = tc.get("function").unwrap_or(tc);
                        let name = func.get("name").and_then(|n| n.as_str()).unwrap_or("unknown");
                        let args = func.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");
                        parts.push(format!(
                            "<tool_call>\n<tool_name>{name}</tool_name>\n<call_id>{id}</call_id>\n<arguments>{args}</arguments>\n</tool_call>"
                        ));
                    }
                    return parts.join("\n");
                }
            }

            // Handle tool result messages (role: "tool")
            if role == "tool" {
                let call_id = msg.get("tool_call_id").and_then(|i| i.as_str()).unwrap_or("unknown");
                let content = msg.get("content").and_then(|c| c.as_str()).unwrap_or("");
                return format!(
                    "<tool_result>\n<call_id>{call_id}</call_id>\n<status>success</status>\n<output>{content}</output>\n</tool_result>"
                );
            }

            // Regular text content
            msg.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string()
        }
    }
}

/// Format a conversation message for display in the prompt.
fn format_message(msg: &ConversationMessage) -> String {
    let role_label = match msg.role.as_str() {
        "user" => "Human",
        "assistant" => "Assistant",
        "tool" => "Tool Result",
        _ => &msg.role,
    };
    format!("[{role_label}]\n{}\n", msg.content)
}

/// Format tool definitions as a structured XML block for the prompt.
fn format_tool_definitions(tools: &[ToolDef]) -> String {
    let mut out = String::new();
    out.push_str("<available_tools>\n");
    out.push_str("You have access to the following tools. To use a tool, respond with a <tool_call> XML block.\n\n");

    for tool in tools {
        out.push_str("<tool>\n");
        out.push_str(&format!("<name>{}</name>\n", tool.name));
        if let Some(desc) = &tool.description {
            out.push_str(&format!("<description>{desc}</description>\n"));
        }
        // Format the JSON schema compactly
        let schema_str = serde_json::to_string_pretty(&tool.parameters).unwrap_or_default();
        out.push_str(&format!("<parameters>\n{schema_str}\n</parameters>\n"));
        out.push_str("</tool>\n\n");
    }

    out.push_str(TOOL_CALLING_INSTRUCTIONS);
    out.push_str("\n</available_tools>");
    out
}

/// Instructions appended to the tool definitions block.
/// These tell the model exactly how to format tool calls.
const TOOL_CALLING_INSTRUCTIONS: &str = r#"When you need to use a tool, respond with ONLY the tool call XML block(s) and nothing else before or after them. Use this exact format:

<tool_call>
<tool_name>TOOL_NAME</tool_name>
<call_id>call_UNIQUE_ID</call_id>
<arguments>{"param1": "value1", "param2": "value2"}</arguments>
</tool_call>

Rules:
- The <arguments> content MUST be valid JSON matching the tool's parameter schema.
- Generate a unique call_id for each tool call (e.g., call_1, call_2, etc.).
- You may make multiple tool calls in a single response by including multiple <tool_call> blocks.
- If you do NOT need to use a tool, respond normally with text. Do NOT include any <tool_call> tags in a normal text response.
- NEVER wrap tool calls in markdown code blocks or any other formatting.
"#;

// ============================================================================
// Response Parsing
// ============================================================================

/// A parsed tool call extracted from the model's text response.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedToolCall {
    pub name: String,
    pub call_id: String,
    pub arguments: Value,
}

/// Result of parsing a browser backend response for tool calls.
#[derive(Debug)]
pub enum ParsedResponse {
    /// The response is plain text with no tool calls.
    /// The inner String is the original text (used for Debug and testing).
    #[allow(dead_code)]
    Text(String),
    /// The response contains one or more tool calls, possibly with
    /// surrounding text (which is included as `preamble`).
    ToolCalls {
        preamble: String,
        calls: Vec<ParsedToolCall>,
    },
}

// Pre-compiled regexes for extracting tool calls from model output.
// These are intentionally lenient to handle whitespace variations, extra
// newlines, and other formatting quirks different models produce.
static TOOL_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?s)<tool_call>\s*<tool_name>\s*(.*?)\s*</tool_name>\s*<call_id>\s*(.*?)\s*</call_id>\s*<arguments>\s*(.*?)\s*</arguments>\s*</tool_call>"
    ).expect("tool_call regex must compile")
});

/// Parse the model's text response, extracting any tool calls.
///
/// This function is intentionally very defensive:
/// - Handles extra whitespace/newlines in tags
/// - Handles malformed JSON in arguments (returns raw string as fallback)
/// - Handles partial tool calls (missing fields)
/// - Handles tool calls mixed with prose text
/// - Handles markdown code blocks wrapping tool calls (strips them)
pub fn parse_response(text: &str) -> ParsedResponse {
    // Pre-process: strip markdown code blocks that some models wrap around XML
    let cleaned = strip_markdown_code_blocks(text);

    let mut calls = Vec::new();
    let mut last_end = 0;
    let mut preamble = String::new();

    for cap in TOOL_CALL_RE.captures_iter(&cleaned) {
        let full_match = cap.get(0).unwrap();

        // Collect text before this tool call as preamble
        let before = cleaned[last_end..full_match.start()].trim();
        if !before.is_empty() {
            if !preamble.is_empty() {
                preamble.push('\n');
            }
            preamble.push_str(before);
        }
        last_end = full_match.end();

        let name = cap[1].trim().to_string();
        let call_id = cap[2].trim().to_string();
        let args_raw = cap[3].trim();

        // Attempt to parse arguments as JSON; fall back to wrapping as string
        let arguments = parse_arguments_defensively(args_raw);

        if !name.is_empty() {
            calls.push(ParsedToolCall {
                name,
                call_id: if call_id.is_empty() {
                    format!("call_{}", uuid::Uuid::new_v4().simple())
                } else {
                    call_id
                },
                arguments,
            });
        }
    }

    if calls.is_empty() {
        // No tool calls found — check for malformed variants
        if let Some(fallback_calls) = try_fallback_parsing(&cleaned) {
            return ParsedResponse::ToolCalls {
                preamble: String::new(),
                calls: fallback_calls,
            };
        }
        ParsedResponse::Text(text.to_string())
    } else {
        // Collect any trailing text after the last tool call
        let trailing = cleaned[last_end..].trim();
        if !trailing.is_empty() {
            if !preamble.is_empty() {
                preamble.push('\n');
            }
            preamble.push_str(trailing);
        }
        ParsedResponse::ToolCalls { preamble, calls }
    }
}

/// Strip markdown code fences that models sometimes wrap around XML.
/// Handles ```xml, ```json, ``` and similar patterns.
fn strip_markdown_code_blocks(text: &str) -> String {
    static CODE_BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"```(?:xml|json|text)?\s*\n?([\s\S]*?)\n?\s*```").expect("code block regex")
    });

    // Only strip if the code block contains tool_call tags
    let mut result = text.to_string();
    for cap in CODE_BLOCK_RE.captures_iter(text) {
        let inner = &cap[1];
        if inner.contains("<tool_call>") {
            let full = cap.get(0).unwrap().as_str();
            result = result.replace(full, inner);
        }
    }
    result
}

/// Parse JSON arguments defensively, handling common LLM quirks:
/// - Trailing commas
/// - Single quotes instead of double quotes
/// - Unquoted keys
/// - Completely malformed JSON → wrap as string value
fn parse_arguments_defensively(raw: &str) -> Value {
    // Try parsing as-is first (fast path)
    if let Ok(val) = serde_json::from_str(raw) {
        return val;
    }

    // Try fixing trailing commas: remove comma before } or ]
    let fixed = raw.replace(",}", "}").replace(",]", "]");
    if let Ok(val) = serde_json::from_str(&fixed) {
        return val;
    }

    // Try replacing single quotes with double quotes (only around values)
    let single_to_double = raw.replace('\'', "\"");
    if let Ok(val) = serde_json::from_str(&single_to_double) {
        return val;
    }

    // Give up — wrap the raw text as a JSON string value so it's at least valid JSON.
    // The caller can decide what to do with it.
    Value::String(raw.to_string())
}

/// Fallback parsing for models that produce slightly different XML formats.
/// Tries common variations:
/// - `<function_call>` instead of `<tool_call>`
/// - `<name>` instead of `<tool_name>`
/// - JSON-only output (some models skip the XML and just output JSON)
fn try_fallback_parsing(text: &str) -> Option<Vec<ParsedToolCall>> {
    // Try <function_call> variant
    static FUNCTION_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?s)<function_call>\s*<name>\s*(.*?)\s*</name>\s*(?:<id>\s*(.*?)\s*</id>\s*)?<arguments>\s*(.*?)\s*</arguments>\s*</function_call>"
        ).expect("function_call regex")
    });

    let mut calls = Vec::new();
    for cap in FUNCTION_CALL_RE.captures_iter(text) {
        let name = cap[1].trim().to_string();
        let call_id = cap
            .get(2)
            .map(|m| m.as_str().trim().to_string())
            .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4().simple()));
        let arguments = parse_arguments_defensively(cap[3].trim());
        if !name.is_empty() {
            calls.push(ParsedToolCall {
                name,
                call_id,
                arguments,
            });
        }
    }

    if !calls.is_empty() {
        return Some(calls);
    }

    // Try bare JSON object with "name" and "arguments" keys
    // (some models output function calls as plain JSON)
    if let Ok(obj) = serde_json::from_str::<Value>(text.trim()) {
        if let (Some(name), Some(args)) = (
            obj.get("name").and_then(|n| n.as_str()),
            obj.get("arguments"),
        ) {
            return Some(vec![ParsedToolCall {
                name: name.to_string(),
                call_id: obj.get("id").and_then(|i| i.as_str()).unwrap_or("call_1").to_string(),
                arguments: args.clone(),
            }]);
        }
    }

    None
}

// ============================================================================
// Response Formatting
// ============================================================================

/// Build an API-format response body containing tool calls.
pub fn build_tool_call_response(
    calls: &[ParsedToolCall],
    preamble: &str,
    model: &str,
    format: ApiFormat,
) -> Value {
    match format {
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
            let tool_calls: Vec<Value> = calls
                .iter()
                .map(|tc| {
                    let args_str = match &tc.arguments {
                        Value::String(s) => s.clone(),
                        other => serde_json::to_string(other).unwrap_or_default(),
                    };
                    serde_json::json!({
                        "id": tc.call_id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": args_str
                        }
                    })
                })
                .collect();

            let content = if preamble.is_empty() {
                Value::Null
            } else {
                Value::String(preamble.to_string())
            };

            serde_json::json!({
                "id": format!("chatcmpl-browser-{}", uuid::Uuid::new_v4()),
                "object": "chat.completion",
                "created": chrono::Utc::now().timestamp(),
                "model": model,
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": content,
                        "tool_calls": tool_calls
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {
                    "prompt_tokens": 0,
                    "completion_tokens": 0,
                    "total_tokens": 0
                }
            })
        }
        ApiFormat::Anthropic => {
            let mut content_blocks: Vec<Value> = Vec::new();

            // Add text preamble if present
            if !preamble.is_empty() {
                content_blocks.push(serde_json::json!({
                    "type": "text",
                    "text": preamble
                }));
            }

            // Add tool_use blocks
            for tc in calls {
                content_blocks.push(serde_json::json!({
                    "type": "tool_use",
                    "id": tc.call_id,
                    "name": tc.name,
                    "input": tc.arguments
                }));
            }

            serde_json::json!({
                "id": format!("msg_browser_{}", uuid::Uuid::new_v4()),
                "type": "message",
                "role": "assistant",
                "content": content_blocks,
                "model": model,
                "stop_reason": "tool_use",
                "stop_sequence": null,
                "usage": {
                    "input_tokens": 0,
                    "output_tokens": 0
                }
            })
        }
    }
}

// ============================================================================
// Internal Types
// ============================================================================

/// Internal tool definition (simplified from the full ToolDef in translation_common).
struct ToolDef {
    name: String,
    description: Option<String>,
    parameters: Value,
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_clean_tool_call() {
        let text = r#"<tool_call>
<tool_name>get_weather</tool_name>
<call_id>call_1</call_id>
<arguments>{"location": "NYC", "units": "celsius"}</arguments>
</tool_call>"#;

        match parse_response(text) {
            ParsedResponse::ToolCalls { calls, preamble } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "get_weather");
                assert_eq!(calls[0].call_id, "call_1");
                assert_eq!(calls[0].arguments["location"], "NYC");
                assert!(preamble.is_empty());
            }
            ParsedResponse::Text(_) => panic!("Expected ToolCalls"),
        }
    }

    #[test]
    fn test_parse_multiple_tool_calls() {
        let text = r#"<tool_call>
<tool_name>search</tool_name>
<call_id>call_1</call_id>
<arguments>{"query": "rust programming"}</arguments>
</tool_call>
<tool_call>
<tool_name>read_file</tool_name>
<call_id>call_2</call_id>
<arguments>{"path": "/tmp/test.txt"}</arguments>
</tool_call>"#;

        match parse_response(text) {
            ParsedResponse::ToolCalls { calls, .. } => {
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0].name, "search");
                assert_eq!(calls[1].name, "read_file");
            }
            ParsedResponse::Text(_) => panic!("Expected ToolCalls"),
        }
    }

    #[test]
    fn test_parse_tool_call_with_preamble() {
        let text = r#"Let me check the weather for you.

<tool_call>
<tool_name>get_weather</tool_name>
<call_id>call_1</call_id>
<arguments>{"location": "NYC"}</arguments>
</tool_call>"#;

        match parse_response(text) {
            ParsedResponse::ToolCalls { calls, preamble } => {
                assert_eq!(calls.len(), 1);
                assert!(preamble.contains("check the weather"));
            }
            ParsedResponse::Text(_) => panic!("Expected ToolCalls"),
        }
    }

    #[test]
    fn test_parse_no_tool_calls() {
        let text = "The weather in NYC is sunny and 72°F.";
        match parse_response(text) {
            ParsedResponse::Text(t) => assert_eq!(t, text),
            ParsedResponse::ToolCalls { .. } => panic!("Expected Text"),
        }
    }

    #[test]
    fn test_parse_malformed_json_arguments() {
        let text = r#"<tool_call>
<tool_name>search</tool_name>
<call_id>call_1</call_id>
<arguments>{'query': 'test',}</arguments>
</tool_call>"#;

        match parse_response(text) {
            ParsedResponse::ToolCalls { calls, .. } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "search");
                // Should still parse (single quotes fixed or fallback to string)
                assert!(!calls[0].arguments.is_null());
            }
            ParsedResponse::Text(_) => panic!("Expected ToolCalls"),
        }
    }

    #[test]
    fn test_parse_markdown_wrapped_tool_call() {
        let text = "```xml\n<tool_call>\n<tool_name>search</tool_name>\n<call_id>call_1</call_id>\n<arguments>{\"query\": \"test\"}</arguments>\n</tool_call>\n```";

        match parse_response(text) {
            ParsedResponse::ToolCalls { calls, .. } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "search");
            }
            ParsedResponse::Text(_) => panic!("Expected ToolCalls"),
        }
    }

    #[test]
    fn test_parse_fallback_function_call_format() {
        let text = r#"<function_call>
<name>get_weather</name>
<arguments>{"location": "NYC"}</arguments>
</function_call>"#;

        match parse_response(text) {
            ParsedResponse::ToolCalls { calls, .. } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "get_weather");
            }
            ParsedResponse::Text(_) => panic!("Expected ToolCalls"),
        }
    }

    #[test]
    fn test_build_tool_call_response_openai() {
        let calls = vec![ParsedToolCall {
            name: "get_weather".to_string(),
            call_id: "call_1".to_string(),
            arguments: serde_json::json!({"location": "NYC"}),
        }];

        let response = build_tool_call_response(&calls, "", "gpt-4o", ApiFormat::OpenAI);

        assert_eq!(response["choices"][0]["finish_reason"], "tool_calls");
        let tool_calls = response["choices"][0]["message"]["tool_calls"].as_array().unwrap();
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0]["function"]["name"], "get_weather");
        assert_eq!(tool_calls[0]["id"], "call_1");
    }

    #[test]
    fn test_build_tool_call_response_anthropic() {
        let calls = vec![ParsedToolCall {
            name: "get_weather".to_string(),
            call_id: "call_1".to_string(),
            arguments: serde_json::json!({"location": "NYC"}),
        }];

        let response =
            build_tool_call_response(&calls, "", "claude-3-sonnet", ApiFormat::Anthropic);

        assert_eq!(response["stop_reason"], "tool_use");
        let content = response["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "tool_use");
        assert_eq!(content[0]["name"], "get_weather");
        assert_eq!(content[0]["input"]["location"], "NYC");
    }

    #[test]
    fn test_build_tool_augmented_prompt_openai() {
        let payload = serde_json::json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "You are a helpful assistant."},
                {"role": "user", "content": "What's the weather in NYC?"}
            ],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather for a location",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "location": {"type": "string"}
                        }
                    }
                }
            }]
        });

        let prompt = build_tool_augmented_prompt(&payload, ApiFormat::OpenAI);
        assert!(prompt.is_some());
        let prompt = prompt.unwrap();

        // Should contain system message
        assert!(prompt.contains("helpful assistant"));
        // Should contain tool definition
        assert!(prompt.contains("get_weather"));
        assert!(prompt.contains("Get weather for a location"));
        // Should contain user message
        assert!(prompt.contains("weather in NYC"));
        // Should contain instructions
        assert!(prompt.contains("<tool_call>"));
    }

    #[test]
    fn test_build_tool_augmented_prompt_with_tool_results() {
        let payload = serde_json::json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "user", "content": "What's the weather?"},
                {"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "arguments": "{\"location\": \"NYC\"}"
                    }
                }]},
                {"role": "tool", "tool_call_id": "call_1", "content": "72°F and sunny"},
                {"role": "user", "content": "Thanks! What about London?"}
            ],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather",
                    "parameters": {"type": "object", "properties": {"location": {"type": "string"}}}
                }
            }]
        });

        let prompt = build_tool_augmented_prompt(&payload, ApiFormat::OpenAI);
        assert!(prompt.is_some());
        let prompt = prompt.unwrap();

        // Should contain the tool call in XML format
        assert!(prompt.contains("<tool_call>"));
        assert!(prompt.contains("get_weather"));
        // Should contain the tool result
        assert!(prompt.contains("<tool_result>"));
        assert!(prompt.contains("72°F and sunny"));
        // Should contain the follow-up question
        assert!(prompt.contains("London"));
    }

    #[test]
    fn test_no_tools_returns_none() {
        let payload = serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "Hello"}]
        });

        assert!(build_tool_augmented_prompt(&payload, ApiFormat::OpenAI).is_none());
    }

    #[test]
    fn test_extract_tool_definitions_anthropic() {
        let payload = serde_json::json!({
            "tools": [{
                "name": "search",
                "description": "Search the web",
                "input_schema": {
                    "type": "object",
                    "properties": {"query": {"type": "string"}}
                }
            }]
        });

        let tools = extract_tool_definitions(&payload, ApiFormat::Anthropic);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "search");
        assert_eq!(tools[0].description.as_deref(), Some("Search the web"));
    }
}
