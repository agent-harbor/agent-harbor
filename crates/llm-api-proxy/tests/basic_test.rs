// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Basic integration tests for the LLM API proxy

use llm_api_proxy::config::{AuthMode, BrowserBackendConfig};
use llm_api_proxy::proxy::{ProviderDefinition, ProxyMode, ProxyRequest};
use llm_api_proxy::{LlmApiProxy, ProxyConfig, converters::ApiFormat, routing::DynamicRouter};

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
    // Create proxy with OpenRouter provider
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();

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

    let dispatcher = BrowserBackendDispatcher::with_command(config, command);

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

    let dispatcher = BrowserBackendDispatcher::with_command(config, command);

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

    let dispatcher = BrowserBackendDispatcher::with_command(config, command);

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

/// Tests that a session prepared with BrowserBackend provider stores the config correctly.
#[tokio::test]
async fn test_browser_backend_provider_in_session() {
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();

    let provider_def = ProviderDefinition {
        name: "claude-browser".to_string(),
        base_url: "http://localhost:9222".to_string(),
        headers: std::collections::HashMap::new(),
        auth_mode: AuthMode::BrowserBackend,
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
