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
