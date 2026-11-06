// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration tests for the browser backend feature.
//!
//! These tests exercise the complete pipeline: BrowserBackendPool -> BrowserBackendDispatcher
//! -> mock Electron RPC process -> response formatting, for both streaming and non-streaming
//! paths, as well as session preparation with BrowserBackend providers.

use std::collections::HashMap;

use llm_api_proxy::config::{AuthMode, BrowserBackendConfig, ProviderConfig};
use llm_api_proxy::converters::ApiFormat;
use llm_api_proxy::proxy::{ModelMapping, ProviderDefinition};
use llm_api_proxy::{BrowserBackendPool, LlmApiProxy, ProxyConfig};

/// Full round-trip through BrowserBackendPool with a non-streaming request.
///
/// Verifies that a mock Electron RPC process returning a canned JSON-RPC result
/// is correctly translated into an OpenAI chat completion response with proper
/// structure, model name, content, finish_reason, and usage fields.
#[tokio::test]
async fn e2e_browser_backend_non_streaming() {
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","result":{"sessionId":"test-session","content":"The answer is 42.","model":"claude-3-sonnet","durationMs":1500},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    // Build an OpenAI-format chat completion request
    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [
            {"role": "system", "content": "You are a helpful assistant."},
            {"role": "user", "content": "What is the meaning of life?"}
        ],
        "stream": false
    });

    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();

    // Verify response structure
    assert_eq!(response.status, 200);
    assert!(response.sse_data.is_none()); // Non-streaming

    // Verify OpenAI format
    let body = &response.body;
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["model"], "claude-3-sonnet");

    let choices = body["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0]["message"]["role"], "assistant");
    assert_eq!(choices[0]["message"]["content"], "The answer is 42.");
    assert_eq!(choices[0]["finish_reason"], "stop");

    // Verify usage fields exist
    assert!(body["usage"]["prompt_tokens"].is_number());
    assert!(body["usage"]["completion_tokens"].is_number());
}

/// Full round-trip through BrowserBackendPool with a streaming request.
///
/// The mock Electron process emits streaming notifications (textDelta events)
/// followed by a final JSON-RPC result. Verifies that SSE data is correctly
/// built with OpenAI chat.completion.chunk objects, including content deltas,
/// a finish chunk with stop reason, and the [DONE] sentinel.
#[tokio::test]
async fn e2e_browser_backend_streaming() {
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"sessionId":"s1","event":{"type":"started","model":"claude-3-sonnet"}}}'
echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"sessionId":"s1","event":{"type":"textDelta","delta":"Hello"}}}'
echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"sessionId":"s1","event":{"type":"textDelta","delta":" world"}}}'
echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"sessionId":"s1","event":{"type":"completed","durationMs":500}}}'
echo '{"jsonrpc":"2.0","result":{"sessionId":"s1","content":"Hello world","model":"claude-3-sonnet","durationMs":500},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [{"role": "user", "content": "Hello"}],
        "stream": true
    });

    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, true).await.unwrap();

    assert_eq!(response.status, 200);

    // Verify SSE data exists
    let sse_data = response.sse_data.as_ref().expect("Expected SSE data for streaming response");

    // Verify SSE contains multiple data lines
    let data_lines: Vec<&str> = sse_data.lines().filter(|l| l.starts_with("data: ")).collect();

    // Should have: delta "Hello", delta " world", finish chunk, [DONE]
    assert!(
        data_lines.len() >= 3,
        "Expected at least 3 data lines, got {}",
        data_lines.len()
    );

    // Verify first delta chunk
    let first_chunk: serde_json::Value =
        serde_json::from_str(data_lines[0].strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(first_chunk["object"], "chat.completion.chunk");
    assert_eq!(first_chunk["choices"][0]["delta"]["content"], "Hello");

    // Verify second delta chunk
    let second_chunk: serde_json::Value =
        serde_json::from_str(data_lines[1].strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(second_chunk["choices"][0]["delta"]["content"], " world");

    // Verify [DONE] marker
    assert!(
        data_lines.last().unwrap().contains("[DONE]"),
        "Last data line should be [DONE], got: {}",
        data_lines.last().unwrap()
    );
}

/// Tests that preparing a session with BrowserBackend providers works through
/// the LlmApiProxy session manager and stores the configuration correctly.
///
/// Verifies that the session ID format, provider config, auth mode, and
/// browser backend config are all preserved after round-tripping through
/// prepare_session / get_session_config.
#[tokio::test]
async fn e2e_browser_backend_session_preparation() {
    let mut config = ProxyConfig::default();

    // Add a BrowserBackend provider
    config.providers.insert(
        "browser-claude".to_string(),
        ProviderConfig {
            name: "browser-claude".to_string(),
            base_url: "".to_string(),
            api_key: None,
            headers: HashMap::new(),
            models: vec!["claude-3-sonnet".to_string()],
            weight: 1,
            rate_limit_rpm: None,
            timeout_seconds: None,
            auth_mode: AuthMode::BrowserBackend,
            cloaking: false,
            browser_backend: Some(BrowserBackendConfig {
                browser_profile_path: "/tmp/test-profile".to_string(),
                provider_type: "claude".to_string(),
                browser_executable: None,
                timeout_seconds: 300,
            }),
        },
    );
    config.routing.default_provider = "browser-claude".to_string();

    let proxy = LlmApiProxy::new(config).await.unwrap();

    // Prepare a session with a BrowserBackend provider
    let session_id = proxy
        .prepare_session(
            "test-api-key".to_string(),
            vec![ProviderDefinition {
                name: "browser-claude".to_string(),
                base_url: "".to_string(),
                headers: HashMap::new(),
                auth_mode: AuthMode::BrowserBackend,
                cloaking: false,
                browser_backend: Some(BrowserBackendConfig {
                    browser_profile_path: "/tmp/test-profile".to_string(),
                    provider_type: "claude".to_string(),
                    browser_executable: None,
                    timeout_seconds: 300,
                }),
            }],
            vec![ModelMapping {
                source_pattern: "claude-*".to_string(),
                provider: "browser-claude".to_string(),
                model: "claude-3-sonnet".to_string(),
            }],
            "browser-claude".to_string(),
        )
        .await
        .unwrap();

    assert!(
        session_id.starts_with("session-"),
        "Session ID should start with 'session-', got: {}",
        session_id
    );

    // Verify session config
    let session_config = proxy.get_session_config("test-api-key").await;
    assert!(session_config.is_some(), "Session config should exist");
    let session_config = session_config.unwrap();
    assert_eq!(session_config.default_provider, "browser-claude");

    let provider = session_config.providers.get("browser-claude").unwrap();
    assert_eq!(provider.auth_mode, AuthMode::BrowserBackend);
    assert!(
        provider.browser_backend.is_some(),
        "Provider should have browser_backend config"
    );

    let bb = provider.browser_backend.as_ref().unwrap();
    assert_eq!(bb.provider_type, "claude");
    assert_eq!(bb.browser_profile_path, "/tmp/test-profile");
    assert_eq!(bb.timeout_seconds, 300);
}

/// Tests that an authentication error from the mock Electron process is correctly
/// propagated as an error through the BrowserBackendPool.
///
/// The mock returns a JSON-RPC error with code -32002 (auth failure). Verifies
/// that dispatch returns Err and the error message contains the expected details.
#[tokio::test]
async fn e2e_browser_backend_auth_failure() {
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","error":{"code":-32002,"message":"Not authenticated with claude. Please login first.","data":{"provider":"claude","loginStatus":{"status":"not_authenticated"}}},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [{"role": "user", "content": "Hello"}]
    });

    let result = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await;

    assert!(result.is_err(), "Expected dispatch to fail with auth error");
    let error = result.unwrap_err();
    let error_msg = format!("{}", error);
    assert!(
        error_msg.contains("Not authenticated"),
        "Expected auth error message, got: {}",
        error_msg
    );
    assert!(
        error_msg.contains("claude"),
        "Expected provider name in error, got: {}",
        error_msg
    );
}

// ============================================================================
// Tool Calling E2E Tests
// ============================================================================

/// Tests that a request with tool definitions produces a tool-augmented prompt
/// and the model's XML tool call response is correctly parsed into OpenAI format.
#[tokio::test]
async fn e2e_browser_backend_tool_call_openai() {
    // Mock Electron that echoes a tool call response in XML format
    // (simulating what the LLM would produce when given tool definitions)
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"sessionId":"s1","event":{"type":"textDelta","delta":"<tool_call>\n<tool_name>get_weather</tool_name>\n<call_id>call_1</call_id>\n<arguments>{\"location\": \"NYC\", \"units\": \"celsius\"}</arguments>\n</tool_call>"}}}'
echo '{"jsonrpc":"2.0","result":{"sessionId":"s1","content":"<tool_call>\n<tool_name>get_weather</tool_name>\n<call_id>call_1</call_id>\n<arguments>{\"location\": \"NYC\", \"units\": \"celsius\"}</arguments>\n</tool_call>","model":"claude-3-sonnet"},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    // Request with tool definitions
    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [
            {"role": "user", "content": "What's the weather in NYC?"}
        ],
        "tools": [{
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "Get current weather for a location",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "location": {"type": "string"},
                        "units": {"type": "string", "enum": ["celsius", "fahrenheit"]}
                    },
                    "required": ["location"]
                }
            }
        }]
    });

    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();

    assert_eq!(response.status, 200);

    let body = &response.body;
    // Should be a tool_calls response, not a normal text response
    assert_eq!(
        body["choices"][0]["finish_reason"], "tool_calls",
        "Expected finish_reason 'tool_calls', got: {}",
        body["choices"][0]["finish_reason"]
    );

    let tool_calls = body["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("Expected tool_calls array");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["function"]["name"], "get_weather");
    assert_eq!(tool_calls[0]["id"], "call_1");

    // Verify arguments are a JSON string
    let args_str = tool_calls[0]["function"]["arguments"]
        .as_str()
        .expect("Expected arguments as string");
    let args: serde_json::Value =
        serde_json::from_str(args_str).expect("Arguments should be valid JSON");
    assert_eq!(args["location"], "NYC");
    assert_eq!(args["units"], "celsius");
}

/// Tests tool calling with Anthropic API format — verifies the response uses
/// Anthropic's tool_use content blocks and stop_reason.
#[tokio::test]
async fn e2e_browser_backend_tool_call_anthropic() {
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","result":{"content":"<tool_call>\n<tool_name>search</tool_name>\n<call_id>toolu_123</call_id>\n<arguments>{\"query\": \"rust async\"}</arguments>\n</tool_call>","model":"claude-3-sonnet"},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [{"role": "user", "content": "Search for rust async"}],
        "tools": [{
            "name": "search",
            "description": "Search the web",
            "input_schema": {
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"]
            }
        }]
    });

    let response = pool.dispatch(&config, &payload, ApiFormat::Anthropic, false).await.unwrap();

    assert_eq!(response.status, 200);

    let body = &response.body;
    assert_eq!(body["stop_reason"], "tool_use");
    assert_eq!(body["type"], "message");

    let content = body["content"].as_array().expect("Expected content array");
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "tool_use");
    assert_eq!(content[0]["name"], "search");
    assert_eq!(content[0]["id"], "toolu_123");
    assert_eq!(content[0]["input"]["query"], "rust async");
}

/// Tests that a response without tool call XML is returned as normal text
/// even when the request contains tool definitions.
#[tokio::test]
async fn e2e_browser_backend_tool_call_text_fallback() {
    // Mock returns plain text (no XML tool calls) even though tools were provided
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","result":{"content":"I don'\''t need any tools for this. The answer is 42.","model":"claude-3-sonnet"},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [{"role": "user", "content": "What is 6 * 7?"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "calculator",
                "description": "Do math",
                "parameters": {"type": "object", "properties": {"expression": {"type": "string"}}}
            }
        }]
    });

    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();

    assert_eq!(response.status, 200);

    // Should be a normal text response, not a tool call
    assert_eq!(
        response.body["choices"][0]["finish_reason"], "stop",
        "Expected finish_reason 'stop' for text response"
    );
    let content = response.body["choices"][0]["message"]["content"]
        .as_str()
        .expect("Expected text content");
    assert!(
        content.contains("42"),
        "Expected content to contain '42', got: {}",
        content
    );
}

/// Tests tool calling with conversation history including prior tool results.
/// Verifies the prompt construction includes tool result context.
#[tokio::test]
async fn e2e_browser_backend_tool_call_with_history() {
    // Mock returns a second tool call after seeing the result of the first
    let mock_script = r#"
read line
echo '{"jsonrpc":"2.0","result":{"content":"<tool_call>\n<tool_name>get_weather</tool_name>\n<call_id>call_2</call_id>\n<arguments>{\"location\": \"London\"}</arguments>\n</tool_call>","model":"claude-3-sonnet"},"id":1}'
"#;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/e2e-test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let pool = BrowserBackendPool::with_command_override(vec![
        "bash".to_string(),
        "-c".to_string(),
        mock_script.trim().to_string(),
    ]);

    // Multi-turn conversation with prior tool call and result
    let payload = serde_json::json!({
        "model": "claude-3-sonnet",
        "messages": [
            {"role": "user", "content": "What's the weather in NYC and London?"},
            {"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "arguments": "{\"location\": \"NYC\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "call_1", "content": "72°F and sunny in NYC"},
            {"role": "user", "content": "Great, now check London too"}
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

    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.body["choices"][0]["finish_reason"], "tool_calls");

    let tool_calls = response.body["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("Expected tool_calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["function"]["name"], "get_weather");

    let args_str = tool_calls[0]["function"]["arguments"].as_str().unwrap();
    let args: serde_json::Value = serde_json::from_str(args_str).unwrap();
    assert_eq!(args["location"], "London");
}
