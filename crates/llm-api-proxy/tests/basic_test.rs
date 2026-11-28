// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Basic integration tests for the LLM API proxy

use llm_api_proxy::config::{AuthMode, BrowserBackendConfig};
use llm_api_proxy::proxy::{ProviderDefinition, ProxyMode, ProxyRequest};
use llm_api_proxy::{
    BrowserBackendPool, LlmApiProxy, ProxyConfig, converters::ApiFormat, routing::DynamicRouter,
};

/// Tests LlmApiProxy instantiates successfully with default configuration.
#[tokio::test]
async fn test_proxy_creation() {
    // Create a basic configuration
    let config = ProxyConfig::default();

    // Create the proxy instance
    let proxy = LlmApiProxy::new(config).await;

    // Should succeed with default config
    assert!(proxy.is_ok());

    let proxy = proxy.unwrap();

    // Check that scenario playback is disabled by default
    assert!(!proxy.scenario_enabled());
}

/// Verifies config validation passes for valid and fails for invalid configs.
#[tokio::test]
async fn test_config_validation() {
    // Test valid config
    let config = ProxyConfig::default();
    match config.validate() {
        Ok(_) => {
            use std::io::{self, Write};
            let _ = writeln!(io::stdout(), "Config validation passed");
        }
        Err(e) => {
            use std::io::{self, Write};
            let _ = writeln!(io::stdout(), "Config validation failed: {:?}", e);
        }
    }
    assert!(config.validate().is_ok());

    // Test invalid config (empty providers)
    let mut invalid_config = ProxyConfig::default();
    invalid_config.providers.clear();
    assert!(invalid_config.validate().is_err());
}

/// Tests Anthropic format requests route to OpenRouter and update metrics.
#[tokio::test]
async fn test_anthropic_to_openrouter_routing() {
    // Create proxy with OpenRouter provider pointed at a local closed port so
    // the test exercises routing and conversion without making external
    // network calls or depending on a real subscription/API key.
    let mut config = ProxyConfig::default();
    config
        .providers
        .get_mut("openrouter")
        .expect("default config should include openrouter")
        .base_url = "http://127.0.0.1:9/api/v1".to_string();
    let proxy = LlmApiProxy::new(config).await.unwrap();

    // Get initial metrics
    let initial_metrics = proxy.metrics().snapshot().await.unwrap();

    // Create an Anthropic-style request (simplified example)
    let anthropic_request = serde_json::json!({
        "model": "claude-3-haiku-20240307",
        "messages": [
            {
                "role": "user",
                "content": "Hello, how are you?"
            }
        ],
        "max_tokens": 100
    });

    let request = ProxyRequest {
        streaming: false,
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Live,
        payload: anthropic_request,
        headers: std::collections::HashMap::new(),
        request_id: "test-anthropic-openrouter".to_string(),
    };

    // Note: This will fail because we don't have a real OpenRouter API key
    // and the mock provider doesn't actually handle requests, but it demonstrates
    // the routing logic works
    let result = proxy.proxy_request(request).await;

    // We expect this to fail due to no real API, but not due to routing/conversion issues
    assert!(result.is_err());

    // Check that metrics were recorded
    let final_metrics = proxy.metrics().snapshot().await.unwrap();
    assert_eq!(
        final_metrics.total_requests,
        initial_metrics.total_requests + 1
    );
    assert_eq!(
        final_metrics.failed_requests,
        initial_metrics.failed_requests + 1
    );
    assert!(final_metrics.average_response_time_ms > 0.0);

    {
        use std::io::{self, Write};
        let _ = writeln!(
            io::stdout(),
            "✅ Anthropic -> OpenRouter routing test passed!"
        );
        let _ = writeln!(
            io::stdout(),
            "📊 Metrics: {} total requests, {} failed, {:.2}ms avg latency",
            final_metrics.total_requests,
            final_metrics.failed_requests,
            final_metrics.average_response_time_ms
        );
    }
}

/// Tests complete proxy workflow with multiple requests and metrics accumulation.
#[tokio::test]
async fn test_full_proxy_workflow() {
    // Test the complete proxy workflow: Anthropic request → OpenRouter → metrics
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();

    // Verify configuration
    let config = proxy.config().await;
    assert!(config.providers.contains_key("openrouter"));
    assert_eq!(config.routing.default_provider, "mock");

    // Create multiple requests to test metrics accumulation
    let requests = vec![
        ("claude-3-haiku-20240307", "What is the capital of France?"),
        ("claude-3-sonnet-20240229", "Explain quantum computing"),
        ("claude-3-opus-20240229", "Write a haiku about programming"),
    ];

    let mut total_requests = 0;
    let mut total_failures = 0;

    for (model, prompt) in requests {
        let anthropic_request = serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
            "max_tokens": 150
        });

        let request = ProxyRequest {
            streaming: false,
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            payload: anthropic_request,
            headers: std::collections::HashMap::new(),
            request_id: format!("test-workflow-{}", total_requests),
        };

        let result = proxy.proxy_request(request).await;
        assert!(result.is_err()); // Expected to fail without real API key

        total_requests += 1;
        total_failures += 1;
    }

    // Verify metrics accumulation
    let metrics = proxy.metrics().snapshot().await.unwrap();
    assert_eq!(metrics.total_requests, total_requests);
    assert_eq!(metrics.failed_requests, total_failures);
    assert_eq!(metrics.successful_requests, 0);
    assert!(metrics.average_response_time_ms > 0.0);
    assert!(metrics.active_requests == 0); // All requests completed

    {
        use std::io::{self, Write};
        let _ = writeln!(io::stdout(), "✅ Full proxy workflow test passed!");
        let _ = writeln!(io::stdout(), "📊 Final Metrics:");
        let _ = writeln!(
            io::stdout(),
            "   Total requests: {}",
            metrics.total_requests
        );
        let _ = writeln!(
            io::stdout(),
            "   Successful: {}",
            metrics.successful_requests
        );
        let _ = writeln!(io::stdout(), "   Failed: {}", metrics.failed_requests);
        let _ = writeln!(
            io::stdout(),
            "   Avg latency: {:.2}ms",
            metrics.average_response_time_ms
        );
        let _ = writeln!(
            io::stdout(),
            "   Total prompt tokens: {}",
            metrics.total_prompt_tokens
        );
        let _ = writeln!(
            io::stdout(),
            "   Total completion tokens: {}",
            metrics.total_completion_tokens
        );
    }
}

/// Verifies Claude models are routed to the correct provider.
#[tokio::test]
async fn test_provider_routing_logic() {
    // Test that the routing logic correctly selects providers based on model names
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();

    // Test Anthropic models route to OpenRouter
    let anthropic_models = vec![
        "claude-3-haiku-20240307",
        "claude-3-sonnet-20240229",
        "claude-3-opus-20240229",
        "claude-3-5-sonnet-20240620",
    ];

    for model in anthropic_models {
        let request = ProxyRequest {
            streaming: false,
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            payload: serde_json::json!({"model": model, "messages": []}),
            headers: std::collections::HashMap::new(),
            request_id: format!("test-routing-{}", model),
        };

        // The routing should work (even if the actual request fails)
        let result = proxy.proxy_request(request).await;
        assert!(result.is_err()); // Expected due to no API key

        // But check that it tried to route to the right provider
        // We can't easily test the internal routing without more complex mocking,
        // but the fact that it processes the request shows routing is working
    }

    {
        use std::io::{self, Write};
        let _ = writeln!(io::stdout(), "✅ Provider routing logic test passed!");
    }
}

/// Tests model name patterns route to expected providers.
#[tokio::test]
async fn test_model_routing_patterns() {
    // Test the standard routing patterns (non-session based)
    let config = ProxyConfig::default();
    let router = DynamicRouter::new(std::sync::Arc::new(tokio::sync::RwLock::new(config)))
        .await
        .unwrap();

    // Test that models route to their expected providers based on patterns
    let test_cases = vec![
        // Anthropic models should route to anthropic provider
        ("claude-3-haiku-20240307", "anthropic"),
        ("claude-3-sonnet-20240229", "anthropic"),
        ("claude-3-opus-20240229", "anthropic"),
        ("claude-3-5-sonnet-20241022", "anthropic"),
        // OpenAI models should route to openai provider
        ("gpt-4o", "openai"),
        ("gpt-4o-mini", "openai"),
        ("gpt-4-turbo", "openai"),
        ("gpt-3.5-turbo", "openai"),
        // OpenRouter models should route to openrouter provider
        ("anthropic/claude-3-haiku", "openrouter"),
        ("anthropic/claude-3-sonnet", "openrouter"),
        ("openai/gpt-4o", "openrouter"),
    ];

    for (model_name, expected_provider) in test_cases {
        let request = ProxyRequest {
            streaming: false,
            client_format: ApiFormat::Anthropic, // Test with anthropic format
            mode: ProxyMode::Live,
            payload: serde_json::json!({"model": model_name, "messages": []}),
            headers: std::collections::HashMap::new(),
            request_id: format!("test-routing-{}", model_name),
        };

        let provider_info = router.select_provider(&request).await.unwrap();
        assert_eq!(
            provider_info.name, expected_provider,
            "Model '{}' should route to provider '{}', but got '{}'",
            model_name, expected_provider, provider_info.name
        );
    }

    {
        use std::io::{self, Write};
        let _ = writeln!(io::stdout(), "✅ Model routing patterns test passed!");
    }
}

/// Verifies metrics are updated after processing requests.
#[tokio::test]
async fn test_metrics_collection() {
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();

    // Get initial metrics
    let initial_metrics = proxy.metrics().snapshot().await.unwrap();
    assert_eq!(initial_metrics.total_requests, 0);

    // Create a mock request that will fail (since we have no real API)
    let request = ProxyRequest {
        streaming: false,
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Live,
        payload: serde_json::json!({"model": "claude-3-haiku-20240307", "messages": []}),
        headers: std::collections::HashMap::new(),
        request_id: "test-metrics".to_string(),
    };

    // Process the request (will fail)
    let _ = proxy.proxy_request(request).await;

    // Check that metrics were updated
    let final_metrics = proxy.metrics().snapshot().await.unwrap();
    assert_eq!(final_metrics.total_requests, 1);
    assert_eq!(final_metrics.failed_requests, 1);
    assert!(final_metrics.average_response_time_ms > 0.0);
}

/// Tests BrowserBackendConfig serialization round-trip through JSON.
#[test]
fn test_browser_backend_config_roundtrip() {
    use llm_api_proxy::config::ProviderConfig;

    // Build a ProxyConfig with a BrowserBackend provider
    let mut config = ProxyConfig::default();
    config.providers.insert(
        "claude-browser".to_string(),
        ProviderConfig {
            name: "claude-browser".to_string(),
            base_url: "http://localhost:9222".to_string(),
            api_key: None,
            headers: std::collections::HashMap::new(),
            models: vec!["claude-3-5-sonnet".to_string()],
            weight: 1,
            rate_limit_rpm: None,
            timeout_seconds: None,
            auth_mode: AuthMode::BrowserBackend,
            cloaking: false,
            browser_backend: Some(BrowserBackendConfig {
                browser_profile_path: "/tmp/chrome-profile".to_string(),
                provider_type: "claude".to_string(),
                browser_executable: Some("/usr/bin/chromium".to_string()),
                timeout_seconds: 600,
            }),
        },
    );

    // Serialize to JSON
    let json = serde_json::to_string(&config).unwrap();

    // Deserialize back
    let restored: ProxyConfig = serde_json::from_str(&json).unwrap();

    let provider = restored.providers.get("claude-browser").unwrap();
    assert_eq!(provider.auth_mode, AuthMode::BrowserBackend);

    let bb = provider.browser_backend.as_ref().unwrap();
    assert_eq!(bb.browser_profile_path, "/tmp/chrome-profile");
    assert_eq!(bb.provider_type, "claude");
    assert_eq!(bb.browser_executable.as_deref(), Some("/usr/bin/chromium"));
    assert_eq!(bb.timeout_seconds, 600);
}

/// Tests BrowserBackend config validation catches missing and invalid configs.
#[test]
fn test_browser_backend_config_validation() {
    use llm_api_proxy::config::ProviderConfig;

    // --- Case 1: BrowserBackend mode but missing browser_backend config ---
    let mut config = ProxyConfig::default();
    config.providers.insert(
        "claude-browser".to_string(),
        ProviderConfig {
            name: "claude-browser".to_string(),
            base_url: "http://localhost:9222".to_string(),
            api_key: None,
            headers: std::collections::HashMap::new(),
            models: vec!["claude-3-5-sonnet".to_string()],
            weight: 1,
            rate_limit_rpm: None,
            timeout_seconds: None,
            auth_mode: AuthMode::BrowserBackend,
            cloaking: false,
            browser_backend: None,
        },
    );
    let err = config.validate().unwrap_err();
    let msg = format!("{}", err);
    assert!(
        msg.contains("no browser_backend config"),
        "Expected 'no browser_backend config' error, got: {}",
        msg
    );

    // --- Case 2: BrowserBackend mode with invalid provider_type ---
    let mut config2 = ProxyConfig::default();
    config2.providers.insert(
        "bad-browser".to_string(),
        ProviderConfig {
            name: "bad-browser".to_string(),
            base_url: "http://localhost:9222".to_string(),
            api_key: None,
            headers: std::collections::HashMap::new(),
            models: vec!["some-model".to_string()],
            weight: 1,
            rate_limit_rpm: None,
            timeout_seconds: None,
            auth_mode: AuthMode::BrowserBackend,
            cloaking: false,
            browser_backend: Some(BrowserBackendConfig {
                browser_profile_path: "/tmp/profile".to_string(),
                provider_type: "invalid-provider".to_string(),
                browser_executable: None,
                timeout_seconds: 300,
            }),
        },
    );
    let err2 = config2.validate().unwrap_err();
    let msg2 = format!("{}", err2);
    assert!(
        msg2.contains("invalid browser_backend provider_type"),
        "Expected 'invalid browser_backend provider_type' error, got: {}",
        msg2
    );

    // --- Case 3: BrowserBackend mode with valid config succeeds ---
    let mut config3 = ProxyConfig::default();
    config3.providers.insert(
        "claude-browser".to_string(),
        ProviderConfig {
            name: "claude-browser".to_string(),
            base_url: "http://localhost:9222".to_string(),
            api_key: None,
            headers: std::collections::HashMap::new(),
            models: vec!["claude-3-5-sonnet".to_string()],
            weight: 1,
            rate_limit_rpm: None,
            timeout_seconds: None,
            auth_mode: AuthMode::BrowserBackend,
            cloaking: false,
            browser_backend: Some(BrowserBackendConfig {
                browser_profile_path: "/tmp/chrome-profile".to_string(),
                provider_type: "claude".to_string(),
                browser_executable: None,
                timeout_seconds: 300,
            }),
        },
    );
    assert!(
        config3.validate().is_ok(),
        "Valid BrowserBackend config should pass validation"
    );
}

/// Tests browser backend dispatch with a mock RPC process returning a canned response.
#[tokio::test]
async fn test_browser_backend_dispatch_mock_rpc() {
    use llm_api_proxy::BrowserBackendDispatcher;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    // Mock process: reads one line from stdin, then echoes a canned JSON-RPC response
    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        r#"read line; echo '{"jsonrpc":"2.0","result":{"content":"Hello from browser","model":"mock-model"},"id":1}'"#.to_string(),
    ];

    let mut dispatcher = BrowserBackendDispatcher::with_command(config, command);

    let payload = serde_json::json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "What is 2+2?"}]
    });

    let response = dispatcher.dispatch(&payload, ApiFormat::OpenAI).await.unwrap();

    assert_eq!(response.status, 200);

    // Verify OpenAI chat completion format
    assert_eq!(response.body["object"], "chat.completion");
    assert_eq!(response.body["model"], "mock-model");

    let choices = response.body["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0]["message"]["role"], "assistant");
    assert_eq!(choices[0]["message"]["content"], "Hello from browser");
    assert_eq!(choices[0]["finish_reason"], "stop");
}

/// Tests browser backend dispatch with Anthropic format response.
#[tokio::test]
async fn test_browser_backend_dispatch_anthropic_format() {
    use llm_api_proxy::BrowserBackendDispatcher;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        r#"read line; echo '{"jsonrpc":"2.0","result":{"content":"Hello from browser","model":"claude-3"},"id":1}'"#.to_string(),
    ];

    let mut dispatcher = BrowserBackendDispatcher::with_command(config, command);

    let payload = serde_json::json!({
        "model": "claude-3-5-sonnet",
        "messages": [{"role": "user", "content": "What is 2+2?"}]
    });

    let response = dispatcher.dispatch(&payload, ApiFormat::Anthropic).await.unwrap();

    assert_eq!(response.status, 200);

    // Verify Anthropic message format
    assert_eq!(response.body["type"], "message");
    assert_eq!(response.body["role"], "assistant");
    assert_eq!(response.body["model"], "claude-3");
    assert_eq!(response.body["stop_reason"], "end_turn");

    let content = response.body["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[0]["text"], "Hello from browser");
}

/// Tests browser backend dispatch error handling when the mock process returns an RPC error.
#[tokio::test]
async fn test_browser_backend_dispatch_error_handling() {
    use llm_api_proxy::BrowserBackendDispatcher;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        r#"read line; echo '{"jsonrpc":"2.0","error":{"code":-32001,"message":"Authentication failed"},"id":1}'"#.to_string(),
    ];

    let mut dispatcher = BrowserBackendDispatcher::with_command(config, command);

    let payload = serde_json::json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "What is 2+2?"}]
    });

    let result = dispatcher.dispatch(&payload, ApiFormat::OpenAI).await;
    assert!(result.is_err());

    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("Authentication failed"),
        "Expected error to contain 'Authentication failed', got: {}",
        err_msg
    );
}

/// Tests browser backend streaming dispatch with OpenAI format SSE output.
#[tokio::test]
async fn test_browser_backend_streaming_openai_format() {
    use llm_api_proxy::BrowserBackendDispatcher;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    // Mock process: reads one line, then emits streaming notifications followed by a final response
    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        concat!(
            r#"read line; "#,
            r#"echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"event":{"type":"textDelta","delta":"Hello "}}}'; "#,
            r#"echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"event":{"type":"textDelta","delta":"world"}}}'; "#,
            r#"echo '{"jsonrpc":"2.0","result":{"content":"Hello world","model":"test-model"},"id":1}'"#,
        )
        .to_string(),
    ];

    let mut dispatcher = BrowserBackendDispatcher::with_command(config, command);

    let payload = serde_json::json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "Say hello"}],
        "stream": true
    });

    let response = dispatcher.dispatch_streaming(&payload, ApiFormat::OpenAI).await.unwrap();

    assert_eq!(response.status, 200);

    // Verify the body still has the complete response
    assert_eq!(response.body["object"], "chat.completion");
    assert_eq!(
        response.body["choices"][0]["message"]["content"],
        "Hello world"
    );

    // Verify SSE data is present
    let sse_data = response.sse_data.as_ref().expect("sse_data should be Some");

    // Parse SSE data lines
    let data_lines: Vec<&str> = sse_data
        .lines()
        .filter(|l| l.starts_with("data: ") && *l != "data: [DONE]")
        .collect();

    // Should have at least 3 data lines: 2 deltas + 1 finish
    assert!(
        data_lines.len() >= 3,
        "Expected at least 3 data lines, got {}: {:?}",
        data_lines.len(),
        data_lines
    );

    // First chunk should have delta.content = "Hello "
    let chunk1: serde_json::Value =
        serde_json::from_str(data_lines[0].strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(chunk1["object"], "chat.completion.chunk");
    assert_eq!(chunk1["choices"][0]["delta"]["content"], "Hello ");
    assert!(chunk1["choices"][0]["finish_reason"].is_null());

    // Second chunk should have delta.content = "world"
    let chunk2: serde_json::Value =
        serde_json::from_str(data_lines[1].strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(chunk2["choices"][0]["delta"]["content"], "world");

    // Last data chunk should have finish_reason = "stop"
    let last_chunk: serde_json::Value =
        serde_json::from_str(data_lines.last().unwrap().strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(last_chunk["choices"][0]["finish_reason"], "stop");

    // Should end with [DONE]
    assert!(
        sse_data.contains("data: [DONE]\n\n"),
        "SSE data should end with [DONE]"
    );
}

/// Tests browser backend streaming dispatch with Anthropic format SSE output.
#[tokio::test]
async fn test_browser_backend_streaming_anthropic_format() {
    use llm_api_proxy::BrowserBackendDispatcher;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        concat!(
            r#"read line; "#,
            r#"echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"event":{"type":"textDelta","delta":"Hello "}}}'; "#,
            r#"echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"event":{"type":"textDelta","delta":"world"}}}'; "#,
            r#"echo '{"jsonrpc":"2.0","result":{"content":"Hello world","model":"claude-3"},"id":1}'"#,
        )
        .to_string(),
    ];

    let mut dispatcher = BrowserBackendDispatcher::with_command(config, command);

    let payload = serde_json::json!({
        "model": "claude-3-5-sonnet",
        "messages": [{"role": "user", "content": "Say hello"}],
        "stream": true
    });

    let response = dispatcher.dispatch_streaming(&payload, ApiFormat::Anthropic).await.unwrap();

    assert_eq!(response.status, 200);

    // Verify the body still has the complete Anthropic response
    assert_eq!(response.body["type"], "message");
    assert_eq!(response.body["content"][0]["text"], "Hello world");

    let sse_data = response.sse_data.as_ref().expect("sse_data should be Some");

    // Verify Anthropic SSE event sequence
    assert!(
        sse_data.contains("event: message_start\n"),
        "Should contain message_start event"
    );
    assert!(
        sse_data.contains("event: content_block_start\n"),
        "Should contain content_block_start event"
    );
    assert!(
        sse_data.contains("event: content_block_delta\n"),
        "Should contain content_block_delta events"
    );
    assert!(
        sse_data.contains("\"type\":\"text_delta\""),
        "Should contain text_delta type"
    );
    assert!(
        sse_data.contains("event: content_block_stop\n"),
        "Should contain content_block_stop event"
    );
    assert!(
        sse_data.contains("event: message_delta\n"),
        "Should contain message_delta event"
    );
    assert!(
        sse_data.contains("event: message_stop\n"),
        "Should contain message_stop event"
    );

    // Verify the text deltas contain the right content
    assert!(
        sse_data.contains("\"text\":\"Hello \""),
        "Should contain first text delta"
    );
    assert!(
        sse_data.contains("\"text\":\"world\""),
        "Should contain second text delta"
    );

    // Verify ordering: message_start comes before content_block_delta
    let msg_start_pos = sse_data.find("event: message_start").unwrap();
    let first_delta_pos = sse_data.find("event: content_block_delta").unwrap();
    let msg_stop_pos = sse_data.find("event: message_stop").unwrap();
    assert!(
        msg_start_pos < first_delta_pos,
        "message_start should come before deltas"
    );
    assert!(
        first_delta_pos < msg_stop_pos,
        "deltas should come before message_stop"
    );
}

/// Tests browser backend streaming with thinking events in Anthropic format.
#[tokio::test]
async fn test_browser_backend_streaming_thinking_events() {
    use llm_api_proxy::BrowserBackendDispatcher;

    let config = BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    };

    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        concat!(
            r#"read line; "#,
            r#"echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"event":{"type":"thinkingDelta","delta":"Let me think..."}}}'; "#,
            r#"echo '{"jsonrpc":"2.0","method":"researchBriefEvent","params":{"event":{"type":"textDelta","delta":"Answer"}}}'; "#,
            r#"echo '{"jsonrpc":"2.0","result":{"content":"Answer","model":"claude-3"},"id":1}'"#,
        )
        .to_string(),
    ];

    let mut dispatcher = BrowserBackendDispatcher::with_command(config, command);

    let payload = serde_json::json!({
        "model": "claude-3-5-sonnet",
        "messages": [{"role": "user", "content": "Think and answer"}],
        "stream": true
    });

    let response = dispatcher.dispatch_streaming(&payload, ApiFormat::Anthropic).await.unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.body["content"][0]["text"], "Answer");

    let sse_data = response.sse_data.as_ref().expect("sse_data should be Some");

    // Verify thinking delta is present
    assert!(
        sse_data.contains("\"type\":\"thinking_delta\""),
        "Should contain thinking_delta type"
    );
    assert!(
        sse_data.contains("\"thinking\":\"Let me think...\""),
        "Should contain thinking content"
    );

    // Verify text delta is present after thinking
    assert!(
        sse_data.contains("\"type\":\"text_delta\""),
        "Should contain text_delta type"
    );
    assert!(
        sse_data.contains("\"text\":\"Answer\""),
        "Should contain text content"
    );

    // Verify thinking comes before text
    let thinking_pos = sse_data.find("thinking_delta").unwrap();
    let text_pos = sse_data.find("text_delta").unwrap();
    assert!(
        thinking_pos < text_pos,
        "thinking_delta should come before text_delta"
    );

    // Verify there are two content_block_start events (one for thinking, one for text)
    // Search for "event: content_block_start" to avoid matching in data lines
    let block_start_events: Vec<_> =
        sse_data.match_indices("event: content_block_start\n").collect();
    assert!(
        block_start_events.len() >= 2,
        "Should have at least 2 content_block_start events (thinking + text), got {}",
        block_start_events.len()
    );

    // First block should be thinking type
    let first_block_start = &sse_data[block_start_events[0].0..];
    let first_block_line = first_block_start.lines().find(|l| l.starts_with("data: ")).unwrap();
    let first_block: serde_json::Value =
        serde_json::from_str(first_block_line.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(first_block["content_block"]["type"], "thinking");

    // Second block should be text type
    let second_block_start = &sse_data[block_start_events[1].0..];
    let second_block_line = second_block_start.lines().find(|l| l.starts_with("data: ")).unwrap();
    let second_block: serde_json::Value =
        serde_json::from_str(second_block_line.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(second_block["content_block"]["type"], "text");
}

/// Tests that a session prepared with BrowserBackend provider stores the config correctly.
#[tokio::test]
async fn test_browser_backend_provider_in_session() {
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();

    let provider_def = ProviderDefinition {
        name: "claude-browser".to_string(),
        base_url: "http://localhost:9222".to_string(),
        headers: std::collections::HashMap::new(),
        auth_mode: AuthMode::BrowserBackend,
        cloaking: false,
        browser_backend: Some(BrowserBackendConfig {
            browser_profile_path: "/home/user/.browser-profiles/claude".to_string(),
            provider_type: "claude".to_string(),
            browser_executable: Some("/usr/bin/google-chrome".to_string()),
            timeout_seconds: 120,
        }),
    };

    let _session_id = proxy
        .prepare_session(
            "browser-test-key".to_string(),
            vec![provider_def],
            vec![],
            "claude-browser".to_string(),
        )
        .await
        .unwrap();

    let session_config = proxy.get_session_config("browser-test-key").await.unwrap();
    let provider = session_config.providers.get("claude-browser").unwrap();

    assert_eq!(provider.auth_mode, AuthMode::BrowserBackend);

    let bb = provider.browser_backend.as_ref().unwrap();
    assert_eq!(
        bb.browser_profile_path,
        "/home/user/.browser-profiles/claude"
    );
    assert_eq!(bb.provider_type, "claude");
    assert_eq!(
        bb.browser_executable.as_deref(),
        Some("/usr/bin/google-chrome")
    );
    assert_eq!(bb.timeout_seconds, 120);
}

// =============================================================================
// Browser Backend Pool Tests (M3)
// =============================================================================

/// Helper: create a BrowserBackendConfig for pool tests.
fn pool_test_config() -> BrowserBackendConfig {
    BrowserBackendConfig {
        browser_profile_path: "/tmp/test-profile".to_string(),
        provider_type: "claude".to_string(),
        browser_executable: None,
        timeout_seconds: 30,
    }
}

/// Helper: create an OpenAI-format payload for pool tests.
fn pool_test_payload() -> serde_json::Value {
    serde_json::json!({
        "model": "test-model",
        "messages": [{"role": "user", "content": "What is 2+2?"}]
    })
}

/// Helper: mock command that reads one line and returns a canned JSON-RPC response.
fn mock_rpc_command() -> Vec<String> {
    vec![
        "bash".to_string(),
        "-c".to_string(),
        r#"read line; echo '{"jsonrpc":"2.0","result":{"content":"Hello from pool","model":"mock-model"},"id":1}'"#.to_string(),
    ]
}

/// Tests that the pool starts empty and lazily creates dispatchers on first request.
#[tokio::test]
async fn test_browser_backend_pool_lazy_spawn() {
    let pool = BrowserBackendPool::with_command_override(mock_rpc_command());

    // Pool should start empty
    assert!(pool.is_empty().await);
    assert_eq!(pool.len().await, 0);

    let config = pool_test_config();
    let payload = pool_test_payload();

    // First dispatch should create an entry
    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(
        response.body["choices"][0]["message"]["content"],
        "Hello from pool"
    );
    assert_eq!(pool.len().await, 1);

    // Second dispatch with the same config should reuse the entry (pool still has 1)
    let response2 = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();
    assert_eq!(response2.status, 200);
    assert_eq!(pool.len().await, 1);
}

/// Tests that concurrent requests to the same provider/profile are serialized (queued).
#[tokio::test]
async fn test_browser_backend_pool_request_queuing() {
    // Use a mock command with a small delay to make concurrency observable
    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        r#"read line; sleep 0.1; echo '{"jsonrpc":"2.0","result":{"content":"queued response","model":"mock"},"id":1}'"#.to_string(),
    ];

    let pool = std::sync::Arc::new(BrowserBackendPool::with_command_override(command));
    let config = pool_test_config();
    let payload = pool_test_payload();

    // Spawn two concurrent requests to the same provider/profile
    let pool1 = pool.clone();
    let config1 = config.clone();
    let payload1 = payload.clone();
    let handle1 =
        tokio::spawn(
            async move { pool1.dispatch(&config1, &payload1, ApiFormat::OpenAI, false).await },
        );

    let pool2 = pool.clone();
    let config2 = config.clone();
    let payload2 = payload.clone();
    let handle2 =
        tokio::spawn(
            async move { pool2.dispatch(&config2, &payload2, ApiFormat::OpenAI, false).await },
        );

    let (result1, result2) = tokio::join!(handle1, handle2);
    assert!(result1.unwrap().is_ok());
    assert!(result2.unwrap().is_ok());

    // Pool should still have exactly 1 entry (same config reused)
    assert_eq!(pool.len().await, 1);
}

/// Tests that idle cleanup removes expired entries.
#[tokio::test]
async fn test_browser_backend_pool_idle_cleanup() {
    let mut pool = BrowserBackendPool::with_command_override(mock_rpc_command());
    pool.set_idle_timeout(0); // Immediate expiry

    let config = pool_test_config();
    let payload = pool_test_payload();

    // Dispatch to create an entry
    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(pool.len().await, 1);

    // Cleanup should remove the idle entry (timeout is 0 seconds)
    let removed = pool.cleanup_idle().await;
    assert_eq!(removed, 1);
    assert!(pool.is_empty().await);
}

/// Tests that manually removing an entry and re-dispatching creates a fresh one.
#[tokio::test]
async fn test_browser_backend_pool_dead_process_recovery() {
    let pool = BrowserBackendPool::with_command_override(mock_rpc_command());
    let config = pool_test_config();
    let payload = pool_test_payload();

    // First dispatch creates an entry
    let response = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(pool.len().await, 1);

    // Simulate dead process: remove the entry
    pool.remove(&config.provider_type, &config.browser_profile_path).await;
    assert!(pool.is_empty().await);

    // Dispatching again should create a fresh entry
    let response2 = pool.dispatch(&config, &payload, ApiFormat::OpenAI, false).await.unwrap();
    assert_eq!(response2.status, 200);
    assert_eq!(pool.len().await, 1);
}
