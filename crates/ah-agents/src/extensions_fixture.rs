// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic test affordances for the Extras per-agent translation layer (EX2).
//!
//! Two reusable pieces live here so the higher-layer e2e proof (EX2b, in
//! `tests/e2e-tests/acp-client-runs-scenario/`) can consume them without any
//! new proxy introspection endpoint:
//!
//! 1. A **hermetic fixture MCP server** — advertised through the
//!    [`extensions_fixture_mcp`](../../bin/extensions_fixture_mcp.rs) stdio binary — that
//!    exposes a single, stably-named tool ([`FIXTURE_MCP_TOOL_NAME`]). Stdio
//!    transport only, so it never touches the network.
//! 2. A **request-inspection helper** ([`request_advertises_tool`] /
//!    [`request_advertises_skill`]) that answers, over a proxy-captured LLM
//!    request body (Anthropic or OpenAI style), whether the request advertises
//!    a given MCP tool (in `tools`) or a given skill (in the `system` prompt).
//!
//! The tool-detection predicate mirrors the proxy's own capability-fixture
//! surface (`llm_api_proxy::scenario::question_tools::fixture_declares_question_tool`
//! over `canonical_tool_definitions`) but operates directly on a raw request
//! body and carries no proxy dependency, so it is callable from any crate.

use serde_json::{Value as JsonValue, json};

/// The MCP server name the hermetic fixture advertises itself under.
pub const FIXTURE_MCP_SERVER_NAME: &str = "extras-fixture";

/// The stable tool name the hermetic fixture MCP server advertises.
///
/// EX2b asserts this exact name appears in an MCP-capable agent's
/// proxy-captured `tools` array once the fixture Extra is materialized.
pub const FIXTURE_MCP_TOOL_NAME: &str = "extensions_fixture_probe";

/// A one-line human description for the fixture tool.
pub const FIXTURE_MCP_TOOL_DESCRIPTION: &str =
    "Deterministic hermetic probe tool exposed by the Extras fixture MCP server.";

/// The canonical MCP tool definition the fixture server advertises from
/// `tools/list`, in the MCP wire shape (`name` + `description` + `inputSchema`).
pub fn fixture_mcp_tool_definition() -> JsonValue {
    json!({
        "name": FIXTURE_MCP_TOOL_NAME,
        "description": FIXTURE_MCP_TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "echo": {
                    "type": "string",
                    "description": "Text echoed back by the probe tool."
                }
            },
            "additionalProperties": false
        }
    })
}

/// Extract the declared tool array from a captured LLM request body.
///
/// Most HTTP clients put `tools` at the request root; Codex WebSocket clients
/// nest the catalog on a developer `input` item. Both are treated as the same
/// declaration (mirrors `llm_api_proxy::scenario::declared_tool_definitions`).
fn declared_tools(body: &JsonValue) -> Option<&Vec<JsonValue>> {
    body.get("tools").and_then(JsonValue::as_array).or_else(|| {
        body.get("input").and_then(JsonValue::as_array).and_then(|input| {
            input.iter().find_map(|item| item.get("tools").and_then(JsonValue::as_array))
        })
    })
}

/// The name of a single declared-tool entry, across the two array shapes the
/// captured fixtures use: the Anthropic/Responses `name` shape and the
/// chat-completions/Gemini `function.name` shape.
fn tool_entry_name(tool: &JsonValue) -> Option<&str> {
    tool.get("name")
        .and_then(JsonValue::as_str)
        .or_else(|| tool.get("function").and_then(|f| f.get("name")).and_then(JsonValue::as_str))
}

/// Every tool name declared by a captured LLM request body, in declared order.
pub fn advertised_tool_names(body: &JsonValue) -> Vec<String> {
    declared_tools(body)
        .map(|tools| tools.iter().filter_map(tool_entry_name).map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

/// Whether a captured LLM request body advertises the MCP tool `tool_name` in
/// its `tools` declaration (either API-style shape).
pub fn request_advertises_tool(body: &JsonValue, tool_name: &str) -> bool {
    declared_tools(body)
        .is_some_and(|tools| tools.iter().any(|t| tool_entry_name(t) == Some(tool_name)))
}

/// Extract the model-facing system/instructions text from a captured LLM
/// request body.
///
/// Returns the concatenation of **every** system/developer/instruction block,
/// not just the first. This is load-bearing for the Responses "code mode"
/// format newer Codex uses: it does not carry a single `system` string but
/// spreads the instruction surface across **multiple developer messages**
/// (base instructions, tool docs, the on-disk **skill catalog**, environment
/// context, …). A skill advertised to the model lands in a *later* developer
/// block, so returning only the first block (as an earlier version did) would
/// miss it even though the skill deterministically reaches the model. Joining
/// all instruction blocks captures the full surface the model actually sees.
///
/// Handles the API styles the proxy normalizes (mirrors the proxy's private
/// `extract_system_prompt_from_request`):
///
/// - **Anthropic**: top-level `system` (a string, or an array of content
///   blocks with `text`).
/// - **OpenAI chat**: every `messages` entry with `role: "system"`.
/// - **OpenAI Responses**: every `input` item with a
///   `system`/`developer`/`instruction` role.
pub fn extract_system_prompt(body: &JsonValue) -> Option<String> {
    let mut sections: Vec<String> = Vec::new();

    // Anthropic: top-level "system".
    if let Some(system) = body.get("system") {
        if let Some(text) = system.as_str() {
            sections.push(text.to_string());
        } else if let Some(parts) = system.as_array() {
            let texts: Vec<String> = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
                .map(|s| s.to_string())
                .collect();
            if !texts.is_empty() {
                sections.push(texts.join("\n"));
            }
        }
    }

    // OpenAI chat: every system message.
    if let Some(messages) = body.get("messages").and_then(|v| v.as_array()) {
        for message in messages {
            if message.get("role").and_then(|r| r.as_str()) == Some("system") {
                if let Some(text) = message.get("content").and_then(extract_text_from_content) {
                    sections.push(text);
                }
            }
        }
    }

    // OpenAI Responses: every system/developer/instruction input item.
    if let Some(input_items) = body.get("input").and_then(|v| v.as_array()) {
        for item in input_items {
            let role = item.get("role").and_then(|r| r.as_str());
            if matches!(role, Some("system" | "developer" | "instruction")) {
                if let Some(text) = item.get("content").and_then(extract_text_from_content) {
                    sections.push(text);
                }
            }
        }
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n"))
    }
}

/// Pull plain text out of an OpenAI-style `content` value (a bare string, or an
/// array of `{ "text": ... }` / `{ "type": "text", "text": ... }` parts).
fn extract_text_from_content(content: &JsonValue) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    if let Some(parts) = content.as_array() {
        let texts: Vec<String> = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
            .map(|s| s.to_string())
            .collect();
        if !texts.is_empty() {
            return Some(texts.join("\n"));
        }
    }
    None
}

/// Whether a captured LLM request body surfaces the skill `skill_name` in its
/// system prompt (the surface a skill-capable agent uses to advertise a skill
/// to the model).
pub fn request_advertises_skill(body: &JsonValue, skill_name: &str) -> bool {
    extract_system_prompt(body).is_some_and(|prompt| prompt.contains(skill_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn detects_fixture_tool_in_anthropic_tools_array() {
        // Anthropic-style request: `tools` at the root, `name` shape.
        let body = json!({
            "model": "claude-x",
            "system": "You are helpful.",
            "tools": [
                { "name": "Bash", "input_schema": { "type": "object" } },
                fixture_mcp_tool_definition(),
            ],
        });
        assert!(request_advertises_tool(&body, FIXTURE_MCP_TOOL_NAME));
        assert!(!request_advertises_tool(&body, "nonexistent_tool"));
        assert_eq!(
            advertised_tool_names(&body),
            vec!["Bash".to_string(), FIXTURE_MCP_TOOL_NAME.to_string()]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detects_fixture_tool_in_openai_function_tools_array() {
        // OpenAI chat-completions style: `function.name` shape.
        let body = json!({
            "model": "gpt-x",
            "messages": [{ "role": "system", "content": "sys" }],
            "tools": [{
                "type": "function",
                "function": { "name": FIXTURE_MCP_TOOL_NAME, "parameters": { "type": "object" } }
            }],
        });
        assert!(request_advertises_tool(&body, FIXTURE_MCP_TOOL_NAME));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detects_skill_name_in_anthropic_system_string() {
        let body = json!({
            "system": "You may use the figma-wireframing skill when asked.",
        });
        assert!(request_advertises_skill(&body, "figma-wireframing"));
        assert!(!request_advertises_skill(&body, "some-other-skill"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detects_skill_name_in_anthropic_system_block_array() {
        let body = json!({
            "system": [
                { "type": "text", "text": "base instructions" },
                { "type": "text", "text": "Skill: figma-wireframing — wireframe websites." },
            ],
        });
        assert!(request_advertises_skill(&body, "figma-wireframing"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detects_skill_name_in_openai_system_message() {
        let body = json!({
            "messages": [
                { "role": "system", "content": "Loaded skill figma-wireframing." },
                { "role": "user", "content": "hi" },
            ],
        });
        assert!(request_advertises_skill(&body, "figma-wireframing"));
    }

    /// Regression guard for the Responses "code mode" format newer Codex emits:
    /// the instruction surface is spread across MULTIPLE developer messages, and
    /// the on-disk skill catalog lands in a *later* developer block. The
    /// extractor must concatenate every developer/system block (not stop at the
    /// first) so a skill in a later block is still detected. This mirrors the
    /// real proxy-captured `gpt-5.6-sol` request in the EX4b flagship, whose
    /// first developer block is base instructions and whose second developer
    /// block is the skill catalog.
    #[test]
    #[serial_test::parallel(env)]
    fn detects_skill_in_later_responses_developer_block() {
        let body = json!({
            "model": "gpt-5.6-sol",
            "input": [
                { "type": "additional_tools", "role": "developer", "tools": [] },
                {
                    "type": "message",
                    "role": "developer",
                    "content": [{ "type": "text", "text": "You are Codex. Base instructions only." }],
                },
                {
                    "type": "message",
                    "role": "developer",
                    "content": [{
                        "type": "text",
                        "text": "# Available skills\n- extras-fixture-skill-ex4b: Hermetic probe skill."
                    }],
                },
                { "type": "message", "role": "user", "content": [{ "type": "text", "text": "Say hello" }] },
            ],
        });
        // The skill is in the SECOND developer block; the first has only base
        // instructions. A first-block-only extractor would miss it.
        assert!(request_advertises_skill(&body, "extras-fixture-skill-ex4b"));
        assert!(!request_advertises_skill(&body, "never-materialized-skill"));
        // The base-instructions block alone must NOT contain the skill (proving
        // the detection comes from the later catalog block, not the first).
        let first_block_only = json!({
            "model": "gpt-5.6-sol",
            "input": [
                {
                    "type": "message",
                    "role": "developer",
                    "content": [{ "type": "text", "text": "You are Codex. Base instructions only." }],
                },
            ],
        });
        assert!(!request_advertises_skill(
            &first_block_only,
            "extras-fixture-skill-ex4b"
        ));
    }
}
