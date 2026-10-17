// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Subscription credential proxying support for Claude Code OAuth and OpenAI ChatGPT.
//!
//! This module provides the logic needed to proxy requests through subscription credentials
//! (OAuth tokens) instead of standard API keys. This enables users with active Claude or
//! ChatGPT subscriptions to use their existing credentials with Agent Harbor.
//!
//! # Overview
//!
//! When `auth_mode` is set to `OAuthSubscription`, the proxy:
//!
//! 1. **For Anthropic (Claude Code OAuth)**:
//!    - Uses `Authorization: Bearer <token>` instead of `x-api-key`
//!    - Injects required beta headers for Claude Code protocol
//!    - Transforms tool names to PascalCase + `_tool` suffix
//!    - Sets appropriate User-Agent for Claude CLI
//!
//! 2. **For OpenAI (ChatGPT subscription)**:
//!    - Routes to `chatgpt.com/backend-api/codex/responses` instead of `api.openai.com/v1`
//!    - Injects ChatGPT-Account-ID header
//!    - Sets Codex CLI User-Agent
//!
//! Provider-native bearer credentials that must keep their own transport, such
//! as Cursor or GitHub Copilot tokens, use `AuthMode::BearerToken` instead of
//! this module.
//!
//! # Tool Name Transformation
//!
//! The Claude Code subscription API requires tool names in a specific format:
//! - Original: `read_file`, `python-repl`, `listFiles`
//! - Transformed: `ReadFile_tool`, `PythonRepl_tool`, `ListFiles_tool`
//!
//! This is handled by [`transform_tool_name`] and [`transform_request_tool_names`].
//!
//! # References
//!
//! - Claude Code OAuth: <https://docs.anthropic.com/en/docs/build-with-claude/oauth>
//! - Anthropic Beta Headers: <https://docs.anthropic.com/en/api/versioning>

use std::collections::HashMap;

use serde_json::Value;

/// The Anthropic beta feature that admits an OAuth (subscription) bearer token
/// on the Messages API. The remote proxy adds it when it injects a Claude
/// subscription token for an agent that was configured with a placeholder API
/// key (and so did not send it).
pub const ANTHROPIC_OAUTH_BETA_FEATURE: &str = "oauth-2025-04-20";

/// Required Anthropic beta features for Claude Code OAuth mode.
///
/// These features must be enabled via the `anthropic-beta` header when using
/// OAuth subscription tokens with the Claude Code protocol.
pub const ANTHROPIC_BETA_FEATURES: &[&str] = &[
    ANTHROPIC_OAUTH_BETA_FEATURE,
    "claude-code-20250219",
    "interleaved-thinking-2025-05-14",
    "fine-grained-tool-streaming-2025-05-14",
];

/// Anthropic API version header value.
///
/// This is the standard Anthropic API version that must be sent with all requests.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// User-Agent for Claude CLI when using OAuth subscription mode.
pub const CLAUDE_CLI_USER_AGENT: &str = "claude-cli/2.1.2 (external, cli)";

/// User-Agent for Codex CLI when using ChatGPT subscription mode.
pub const CODEX_CLI_USER_AGENT: &str = "codex_cli_rs/1.2.3 (Mac OS 15.3.0; arm64) iterm";

/// ChatGPT backend API base URL for Codex routing.
pub const CHATGPT_BACKEND_API_URL: &str = "https://chatgpt.com/backend-api/codex/responses";

/// Transform a tool name to the Claude Code subscription format.
///
/// The transformation rules are:
/// 1. Split on underscores and hyphens
/// 2. Convert each segment to PascalCase
/// 3. Append `_tool` suffix
///
/// # Examples
///
/// ```
/// use llm_api_proxy::subscription_mode::transform_tool_name;
///
/// assert_eq!(transform_tool_name("read_file"), "ReadFile_tool");
/// assert_eq!(transform_tool_name("python-repl"), "PythonRepl_tool");
/// assert_eq!(transform_tool_name("listFiles"), "Listfiles_tool");
/// assert_eq!(transform_tool_name("Bash"), "Bash_tool");
/// assert_eq!(transform_tool_name("mcp__server__tool"), "McpServerTool_tool");
/// ```
pub fn transform_tool_name(name: &str) -> String {
    // Split on underscores and hyphens
    let segments: Vec<&str> = name.split(['_', '-']).collect();

    let mut result = String::with_capacity(name.len() + 5); // +5 for "_tool"

    for segment in segments {
        if segment.is_empty() {
            continue;
        }
        // Capitalize first character, lowercase the rest
        let mut chars = segment.chars();
        if let Some(first) = chars.next() {
            result.push_str(&first.to_uppercase().to_string());
            result.push_str(&chars.as_str().to_lowercase());
        }
    }

    result.push_str("_tool");
    result
}

/// Transform tool names in a request payload for Claude Code subscription mode.
///
/// This function walks through the request JSON and transforms all tool names
/// in the `tools` array and any tool use references in the messages.
///
/// # Arguments
///
/// * `payload` - The mutable request payload to transform
///
/// # Returns
///
/// Returns `true` if any transformations were made, `false` otherwise.
pub fn transform_request_tool_names(payload: &mut Value) -> bool {
    let mut modified = false;

    // Transform tool definitions in the "tools" array
    if let Some(tools) = payload.get_mut("tools").and_then(|t| t.as_array_mut()) {
        for tool in tools.iter_mut() {
            if let Some(name) = tool.get_mut("name").and_then(|n| n.as_str()).map(|s| s.to_string())
            {
                let transformed = transform_tool_name(&name);
                if transformed != name {
                    *tool.get_mut("name").unwrap() = Value::String(transformed);
                    modified = true;
                }
            }
        }
    }

    // Transform tool use references in messages
    if let Some(messages) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) {
        for message in messages.iter_mut() {
            if let Some(content) = message.get_mut("content").and_then(|c| c.as_array_mut()) {
                for block in content.iter_mut() {
                    // Handle tool_use blocks
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        if let Some(name) =
                            block.get_mut("name").and_then(|n| n.as_str()).map(|s| s.to_string())
                        {
                            let transformed = transform_tool_name(&name);
                            if transformed != name {
                                *block.get_mut("name").unwrap() = Value::String(transformed);
                                modified = true;
                            }
                        }
                    }
                    // Handle tool_result blocks
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                        if let Some(name) = block
                            .get_mut("tool_name")
                            .and_then(|n| n.as_str())
                            .map(|s| s.to_string())
                        {
                            let transformed = transform_tool_name(&name);
                            if transformed != name {
                                *block.get_mut("tool_name").unwrap() = Value::String(transformed);
                                modified = true;
                            }
                        }
                    }
                }
            }
        }
    }

    modified
}

/// Build headers for Anthropic OAuth subscription mode.
///
/// Returns a HashMap with all required headers for Claude Code OAuth:
/// - `Authorization: Bearer <token>`
/// - `anthropic-beta: <features>`
/// - `anthropic-version: 2023-06-01`
/// - `User-Agent: claude-cli/...`
///
/// # Arguments
///
/// * `token` - The OAuth token to use for authorization
pub fn build_anthropic_oauth_headers(token: &str) -> HashMap<String, String> {
    let mut headers = HashMap::new();

    // Use Bearer auth instead of x-api-key
    headers.insert("Authorization".to_string(), format!("Bearer {}", token));

    // Add beta features header
    headers.insert(
        "anthropic-beta".to_string(),
        ANTHROPIC_BETA_FEATURES.join(","),
    );

    // Add version header
    headers.insert(
        "anthropic-version".to_string(),
        ANTHROPIC_VERSION.to_string(),
    );

    // Set User-Agent
    headers.insert("User-Agent".to_string(), CLAUDE_CLI_USER_AGENT.to_string());

    headers
}

/// Build headers for OpenAI ChatGPT subscription mode.
///
/// Returns a HashMap with all required headers for Codex ChatGPT backend:
/// - `Authorization: Bearer <token>`
/// - `ChatGPT-Account-ID: <account_id>` (if provided)
/// - `User-Agent: codex_cli_rs/...`
/// - `originator: codex_cli_rs`
/// - `version: 1.0.0`
/// - `session_id: <uuid>`
///
/// # Arguments
///
/// * `token` - The OAuth token to use for authorization
/// * `account_id` - Optional ChatGPT account ID
/// * `session_id` - Session ID for tracking (should be a UUID)
pub fn build_openai_chatgpt_headers(
    token: &str,
    account_id: Option<&str>,
    session_id: &str,
) -> HashMap<String, String> {
    let mut headers = HashMap::new();

    // Use Bearer auth
    headers.insert("Authorization".to_string(), format!("Bearer {}", token));

    // Add ChatGPT-Account-ID if provided
    if let Some(account_id) = account_id {
        headers.insert("ChatGPT-Account-ID".to_string(), account_id.to_string());
    }

    // Set User-Agent for Codex CLI
    headers.insert("User-Agent".to_string(), CODEX_CLI_USER_AGENT.to_string());

    // Add Codex-specific headers
    headers.insert("originator".to_string(), "codex_cli_rs".to_string());
    headers.insert("version".to_string(), "1.0.0".to_string());
    headers.insert("session_id".to_string(), session_id.to_string());

    headers
}

/// Determine the correct endpoint URL for a provider in OAuth subscription mode.
///
/// # Arguments
///
/// * `provider_name` - The provider name (e.g., "anthropic", "openai")
/// * `original_base_url` - The original base URL configured for the provider
/// * `auth_mode_is_oauth` - Whether OAuth subscription mode is enabled
///
/// # Returns
///
/// The endpoint URL to use for the request.
pub fn get_subscription_endpoint(
    provider_name: &str,
    original_base_url: &str,
    auth_mode_is_oauth: bool,
) -> String {
    if !auth_mode_is_oauth {
        return original_base_url.to_string();
    }

    match provider_name.to_lowercase().as_str() {
        "openai" => {
            // Route to ChatGPT backend API instead of api.openai.com
            CHATGPT_BACKEND_API_URL.to_string()
        }
        _ => {
            // For Anthropic and others, use the original URL
            original_base_url.to_string()
        }
    }
}

/// Check if a token is an Anthropic OAuth token based on its prefix.
///
/// Anthropic OAuth tokens have the prefix `sk-ant-oat01-`.
///
/// # Arguments
///
/// * `token` - The token to check
///
/// # Returns
///
/// `true` if the token appears to be an Anthropic OAuth token.
pub fn is_anthropic_oauth_token(token: &str) -> bool {
    // One rule with the stored-credential classification
    // (`ah_credentials::provider_headers`), which `ah` and the remote proxy use.
    ah_credentials::provider_headers::is_anthropic_oauth_token(token)
}

/// Check if a token is a standard Anthropic API key based on its prefix.
///
/// Standard Anthropic API keys have the prefix `sk-ant-api03-`.
///
/// # Arguments
///
/// * `token` - The token to check
///
/// # Returns
///
/// `true` if the token appears to be a standard Anthropic API key.
pub fn is_anthropic_api_key(token: &str) -> bool {
    token.starts_with("sk-ant-api03-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_transform_tool_name_snake_case() {
        assert_eq!(transform_tool_name("read_file"), "ReadFile_tool");
        assert_eq!(transform_tool_name("write_file"), "WriteFile_tool");
        assert_eq!(
            transform_tool_name("get_current_directory"),
            "GetCurrentDirectory_tool"
        );
    }

    #[test]
    fn test_transform_tool_name_kebab_case() {
        assert_eq!(transform_tool_name("python-repl"), "PythonRepl_tool");
        assert_eq!(transform_tool_name("bash-execute"), "BashExecute_tool");
    }

    #[test]
    fn test_transform_tool_name_camel_case() {
        // camelCase is treated as a single segment, so it becomes Pascalcase_tool
        assert_eq!(transform_tool_name("listFiles"), "Listfiles_tool");
        assert_eq!(transform_tool_name("readFile"), "Readfile_tool");
    }

    #[test]
    fn test_transform_tool_name_pascal_case() {
        assert_eq!(transform_tool_name("Bash"), "Bash_tool");
        assert_eq!(transform_tool_name("Read"), "Read_tool");
    }

    #[test]
    fn test_transform_tool_name_mcp_format() {
        assert_eq!(
            transform_tool_name("mcp__server__tool"),
            "McpServerTool_tool"
        );
        assert_eq!(
            transform_tool_name("mcp__context7__query-docs"),
            "McpContext7QueryDocs_tool"
        );
    }

    #[test]
    fn test_transform_request_tool_names_tools_array() {
        let mut payload = json!({
            "model": "claude-3-opus",
            "tools": [
                { "name": "read_file", "description": "Read a file" },
                { "name": "python-repl", "description": "Python REPL" }
            ],
            "messages": []
        });

        let modified = transform_request_tool_names(&mut payload);

        assert!(modified);
        let tools = payload["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "ReadFile_tool");
        assert_eq!(tools[1]["name"], "PythonRepl_tool");
    }

    #[test]
    fn test_transform_request_tool_names_tool_use_in_messages() {
        let mut payload = json!({
            "model": "claude-3-opus",
            "tools": [],
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "tool_123",
                            "name": "read_file",
                            "input": { "path": "/foo" }
                        }
                    ]
                }
            ]
        });

        let modified = transform_request_tool_names(&mut payload);

        assert!(modified);
        let content = payload["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[0]["name"], "ReadFile_tool");
    }

    #[test]
    fn test_build_anthropic_oauth_headers() {
        let headers = build_anthropic_oauth_headers("sk-ant-oat01-test-token");

        assert_eq!(
            headers.get("Authorization"),
            Some(&"Bearer sk-ant-oat01-test-token".to_string())
        );
        assert!(headers.get("anthropic-beta").unwrap().contains("oauth-2025-04-20"));
        assert!(headers.get("anthropic-beta").unwrap().contains("claude-code-20250219"));
        assert_eq!(
            headers.get("anthropic-version"),
            Some(&"2023-06-01".to_string())
        );
        assert!(headers.get("User-Agent").unwrap().starts_with("claude-cli/"));
    }

    #[test]
    fn test_build_openai_chatgpt_headers() {
        let headers =
            build_openai_chatgpt_headers("test-token", Some("account-123"), "session-uuid");

        assert_eq!(
            headers.get("Authorization"),
            Some(&"Bearer test-token".to_string())
        );
        assert_eq!(
            headers.get("ChatGPT-Account-ID"),
            Some(&"account-123".to_string())
        );
        assert!(headers.get("User-Agent").unwrap().contains("codex_cli_rs"));
        assert_eq!(headers.get("originator"), Some(&"codex_cli_rs".to_string()));
        assert_eq!(headers.get("session_id"), Some(&"session-uuid".to_string()));
    }

    #[test]
    fn test_get_subscription_endpoint() {
        // OpenAI should route to ChatGPT backend
        assert_eq!(
            get_subscription_endpoint("openai", "https://api.openai.com/v1", true),
            CHATGPT_BACKEND_API_URL
        );

        // Anthropic should use original URL
        assert_eq!(
            get_subscription_endpoint("anthropic", "https://api.anthropic.com", true),
            "https://api.anthropic.com"
        );

        // Without OAuth mode, should use original URL
        assert_eq!(
            get_subscription_endpoint("openai", "https://api.openai.com/v1", false),
            "https://api.openai.com/v1"
        );
    }

    #[test]
    fn test_is_anthropic_oauth_token() {
        assert!(is_anthropic_oauth_token("sk-ant-oat01-abcdef123456"));
        assert!(!is_anthropic_oauth_token("sk-ant-api03-abcdef123456"));
        assert!(!is_anthropic_oauth_token("some-other-token"));
    }

    #[test]
    fn test_is_anthropic_api_key() {
        assert!(is_anthropic_api_key("sk-ant-api03-abcdef123456"));
        assert!(!is_anthropic_api_key("sk-ant-oat01-abcdef123456"));
        assert!(!is_anthropic_api_key("some-other-token"));
    }
}
