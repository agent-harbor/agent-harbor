// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for OAuth subscription mode (AuthMode) functionality.
//!
//! These tests verify:
//! 1. Auth mode propagation through prepare-session API
//! 2. Correct header injection for Anthropic OAuth subscription mode
//! 3. Correct routing and headers for OpenAI/Codex ChatGPT subscription mode
//! 4. Tool name transformation for Claude Code subscription mode

use std::collections::HashMap;

use llm_api_proxy::{
    config::AuthMode,
    converters::ApiFormat,
    proxy::{ModelMapping, ProviderDefinition, ProxyMode, ProxyRequest, SessionManager},
    routing::DynamicRouter,
    subscription_mode,
};

/// Tests that auth_mode is correctly propagated from prepare_session to ProviderInfo.
///
/// This verifies the M8 requirement that auth_mode specified in prepare-session
/// is preserved and accessible during routing.
#[tokio::test]
async fn test_auth_mode_propagation_through_prepare_session() {
    // Create a session manager
    let session_manager = SessionManager::new();

    // Prepare a session with OAuthSubscription mode
    let providers = vec![ProviderDefinition {
        name: "anthropic".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert(
                "Authorization".to_string(),
                "Bearer test-oauth-token".to_string(),
            );
            h
        },
        auth_mode: AuthMode::OAuthSubscription,
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-opus-20240229".to_string(),
    }];

    let api_key = "test-session-key";
    let result = session_manager
        .prepare_session(
            api_key.to_string(),
            providers,
            model_mappings,
            "anthropic".to_string(),
        )
        .await;

    assert!(result.is_ok(), "prepare_session should succeed");
    let session_id = result.unwrap();
    assert!(
        session_id.starts_with("session-"),
        "Session ID should have correct prefix"
    );

    // Retrieve the session config and verify auth_mode is preserved
    let session_config = session_manager.get_session_config(api_key).await;
    assert!(
        session_config.is_some(),
        "Session config should be retrievable"
    );

    let config = session_config.unwrap();
    let anthropic_provider = config.providers.get("anthropic");
    assert!(
        anthropic_provider.is_some(),
        "Anthropic provider should exist"
    );
    assert_eq!(
        anthropic_provider.unwrap().auth_mode,
        AuthMode::OAuthSubscription,
        "Auth mode should be OAuthSubscription"
    );
}

/// Tests that auth_mode propagates correctly during routing from session config.
///
/// This verifies that when a session is prepared with OAuthSubscription,
/// the router returns a ProviderInfo with the correct auth_mode.
#[tokio::test]
async fn test_auth_mode_in_provider_info_during_routing() {
    // Create session manager and prepare session with OAuth mode
    let session_manager = SessionManager::new();

    let providers = vec![ProviderDefinition {
        name: "anthropic".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert(
                "Authorization".to_string(),
                "Bearer sk-ant-oat01-test-token".to_string(),
            );
            h
        },
        auth_mode: AuthMode::OAuthSubscription,
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-opus-20240229".to_string(),
    }];

    let api_key = "test-routing-key";
    session_manager
        .prepare_session(
            api_key.to_string(),
            providers,
            model_mappings.clone(),
            "anthropic".to_string(),
        )
        .await
        .expect("Session preparation should succeed");

    // Get session config and create router from it
    let session_config = session_manager.get_session_config(api_key).await.unwrap();
    let router = DynamicRouter::new_from_session(session_config).await.unwrap();

    // Create a request that should route to anthropic
    let request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Live,
        payload: serde_json::json!({
            "model": "claude-3-opus-20240229",
            "messages": [{"role": "user", "content": "test"}],
            "max_tokens": 100
        }),
        headers: {
            let mut h = HashMap::new();
            h.insert("authorization".to_string(), format!("Bearer {}", api_key));
            h
        },
        request_id: "test-auth-routing".to_string(),
        streaming: false,
    };

    // Route the request
    let provider_info = router.select_provider(&request).await;
    assert!(provider_info.is_ok(), "Routing should succeed");

    let provider = provider_info.unwrap();
    assert_eq!(
        provider.name, "anthropic",
        "Should route to anthropic provider"
    );
    assert_eq!(
        provider.auth_mode,
        AuthMode::OAuthSubscription,
        "ProviderInfo should have OAuthSubscription auth_mode"
    );
}

/// Tests that ApiKey auth_mode is preserved as the default.
#[tokio::test]
async fn test_api_key_auth_mode_default() {
    let session_manager = SessionManager::new();

    // Prepare session with default (ApiKey) auth mode
    let providers = vec![ProviderDefinition {
        name: "openai".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert(
                "Authorization".to_string(),
                "Bearer sk-test-api-key".to_string(),
            );
            h
        },
        auth_mode: AuthMode::ApiKey, // Explicit default
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "gpt".to_string(),
        provider: "openai".to_string(),
        model: "gpt-4o".to_string(),
    }];

    session_manager
        .prepare_session(
            "api-key-test".to_string(),
            providers,
            model_mappings,
            "openai".to_string(),
        )
        .await
        .expect("Session preparation should succeed");

    let session_config = session_manager.get_session_config("api-key-test").await.unwrap();
    let openai_provider = session_config.providers.get("openai").unwrap();

    assert_eq!(
        openai_provider.auth_mode,
        AuthMode::ApiKey,
        "Default auth mode should be ApiKey"
    );
}

/// Tests that BearerToken auth_mode is preserved without becoming subscription mode.
#[tokio::test]
async fn test_bearer_token_auth_mode_is_distinct_from_subscription() {
    let session_manager = SessionManager::new();

    let providers = vec![ProviderDefinition {
        name: "github".to_string(),
        base_url: "https://api.individual.githubcopilot.com".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert(
                "Authorization".to_string(),
                "Bearer github-copilot-token".to_string(),
            );
            h
        },
        auth_mode: AuthMode::BearerToken,
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "gpt".to_string(),
        provider: "github".to_string(),
        model: "gpt-4o".to_string(),
    }];

    session_manager
        .prepare_session(
            "bearer-token-test".to_string(),
            providers,
            model_mappings,
            "github".to_string(),
        )
        .await
        .expect("Session preparation should succeed");

    let session_config = session_manager.get_session_config("bearer-token-test").await.unwrap();
    let github_provider = session_config.providers.get("github").unwrap();

    assert_eq!(github_provider.auth_mode, AuthMode::BearerToken);
    assert_eq!(
        github_provider.api_key.as_deref(),
        Some("github-copilot-token")
    );
}

/// Tests Anthropic OAuth header construction via subscription_mode module.
///
/// This verifies the headers built for Claude Code OAuth match expected format:
/// - Authorization: Bearer <token>
/// - anthropic-beta: contains required features
/// - anthropic-version: 2023-06-01
/// - User-Agent: claude-cli/...
#[tokio::test]
async fn test_anthropic_oauth_headers_construction() {
    let token = "sk-ant-oat01-test-oauth-token";
    let headers = subscription_mode::build_anthropic_oauth_headers(token);

    // Verify Authorization header uses Bearer format (not x-api-key)
    assert_eq!(
        headers.get("Authorization"),
        Some(&format!("Bearer {}", token)),
        "Should use Bearer authorization"
    );

    // Verify beta features header
    let beta_header = headers.get("anthropic-beta").expect("Should have anthropic-beta header");
    assert!(
        beta_header.contains("oauth-2025-04-20"),
        "Should include oauth beta feature"
    );
    assert!(
        beta_header.contains("claude-code-20250219"),
        "Should include claude-code beta feature"
    );
    assert!(
        beta_header.contains("interleaved-thinking-2025-05-14"),
        "Should include interleaved-thinking beta feature"
    );

    // Verify version header
    assert_eq!(
        headers.get("anthropic-version"),
        Some(&subscription_mode::ANTHROPIC_VERSION.to_string()),
        "Should have correct anthropic-version"
    );

    // Verify User-Agent
    let user_agent = headers.get("User-Agent").expect("Should have User-Agent header");
    assert!(
        user_agent.starts_with("claude-cli/"),
        "User-Agent should be claude-cli"
    );
    assert!(
        user_agent.contains("external"),
        "User-Agent should indicate external"
    );
}

/// Tests OpenAI/Codex ChatGPT subscription headers construction.
///
/// This verifies the headers built for Codex ChatGPT subscription mode:
/// - Authorization: Bearer <token>
/// - ChatGPT-Account-ID: <account_id>
/// - User-Agent: codex_cli_rs/...
/// - originator: codex_cli_rs
#[tokio::test]
async fn test_openai_chatgpt_subscription_headers() {
    let token = "test-chatgpt-token";
    let account_id = Some("org-abc123");
    let session_id = "session-test-uuid";

    let headers = subscription_mode::build_openai_chatgpt_headers(token, account_id, session_id);

    // Verify Authorization header
    assert_eq!(
        headers.get("Authorization"),
        Some(&format!("Bearer {}", token)),
        "Should use Bearer authorization"
    );

    // Verify ChatGPT-Account-ID header
    assert_eq!(
        headers.get("ChatGPT-Account-ID"),
        Some(&"org-abc123".to_string()),
        "Should have ChatGPT-Account-ID header"
    );

    // Verify User-Agent
    let user_agent = headers.get("User-Agent").expect("Should have User-Agent header");
    assert!(
        user_agent.contains("codex_cli_rs"),
        "User-Agent should be codex_cli_rs"
    );

    // Verify originator header
    assert_eq!(
        headers.get("originator"),
        Some(&"codex_cli_rs".to_string()),
        "Should have originator header"
    );

    // Verify session_id header
    assert_eq!(
        headers.get("session_id"),
        Some(&session_id.to_string()),
        "Should have session_id header"
    );

    // Verify version header
    assert_eq!(
        headers.get("version"),
        Some(&"1.0.0".to_string()),
        "Should have version header"
    );
}

/// Tests that ChatGPT-Account-ID is optional.
#[tokio::test]
async fn test_openai_chatgpt_headers_without_account_id() {
    let token = "test-token";
    let session_id = "session-123";

    let headers = subscription_mode::build_openai_chatgpt_headers(token, None, session_id);

    // Account ID should not be present
    assert!(
        !headers.contains_key("ChatGPT-Account-ID"),
        "ChatGPT-Account-ID should not be present when not provided"
    );

    // Other headers should still be present
    assert!(headers.contains_key("Authorization"));
    assert!(headers.contains_key("User-Agent"));
    assert!(headers.contains_key("originator"));
}

/// Tests subscription endpoint routing for OpenAI.
///
/// Verifies that in OAuthSubscription mode, OpenAI requests route to
/// chatgpt.com/backend-api/codex/responses instead of api.openai.com/v1.
#[tokio::test]
async fn test_openai_subscription_endpoint_routing() {
    // With OAuth subscription mode, should route to ChatGPT backend
    let endpoint =
        subscription_mode::get_subscription_endpoint("openai", "https://api.openai.com/v1", true);

    assert_eq!(
        endpoint,
        subscription_mode::CHATGPT_BACKEND_API_URL,
        "Should route to ChatGPT backend API"
    );
    assert!(
        endpoint.contains("chatgpt.com"),
        "Endpoint should be chatgpt.com"
    );
    assert!(
        endpoint.contains("codex/responses"),
        "Endpoint should include codex/responses path"
    );
}

/// Tests that Anthropic uses original URL in subscription mode.
#[tokio::test]
async fn test_anthropic_subscription_endpoint() {
    let original_url = "https://api.anthropic.com";
    let endpoint = subscription_mode::get_subscription_endpoint("anthropic", original_url, true);

    assert_eq!(
        endpoint, original_url,
        "Anthropic should use original URL in subscription mode"
    );
}

/// Tests that endpoints are unchanged without subscription mode.
#[tokio::test]
async fn test_endpoint_without_subscription_mode() {
    let openai_url = "https://api.openai.com/v1";
    let endpoint = subscription_mode::get_subscription_endpoint("openai", openai_url, false);
    assert_eq!(
        endpoint, openai_url,
        "OpenAI should use original URL without subscription mode"
    );

    let anthropic_url = "https://api.anthropic.com";
    let endpoint = subscription_mode::get_subscription_endpoint("anthropic", anthropic_url, false);
    assert_eq!(
        endpoint, anthropic_url,
        "Anthropic should use original URL without subscription mode"
    );
}

/// Tests tool name transformation for Claude Code subscription mode.
///
/// Claude Code subscription API requires tool names in PascalCase with _tool suffix.
#[tokio::test]
async fn test_tool_name_transformation_snake_case() {
    // snake_case tools
    assert_eq!(
        subscription_mode::transform_tool_name("read_file"),
        "ReadFile_tool"
    );
    assert_eq!(
        subscription_mode::transform_tool_name("write_file"),
        "WriteFile_tool"
    );
    assert_eq!(
        subscription_mode::transform_tool_name("get_current_directory"),
        "GetCurrentDirectory_tool"
    );
}

/// Tests tool name transformation for kebab-case tool names.
#[tokio::test]
async fn test_tool_name_transformation_kebab_case() {
    assert_eq!(
        subscription_mode::transform_tool_name("python-repl"),
        "PythonRepl_tool"
    );
    assert_eq!(
        subscription_mode::transform_tool_name("bash-execute"),
        "BashExecute_tool"
    );
}

/// Tests tool name transformation for already-PascalCase names.
#[tokio::test]
async fn test_tool_name_transformation_pascal_case() {
    assert_eq!(subscription_mode::transform_tool_name("Bash"), "Bash_tool");
    assert_eq!(subscription_mode::transform_tool_name("Read"), "Read_tool");
    assert_eq!(
        subscription_mode::transform_tool_name("Write"),
        "Write_tool"
    );
}

/// Tests tool name transformation for MCP server tool names.
#[tokio::test]
async fn test_tool_name_transformation_mcp_format() {
    assert_eq!(
        subscription_mode::transform_tool_name("mcp__server__tool"),
        "McpServerTool_tool"
    );
    assert_eq!(
        subscription_mode::transform_tool_name("mcp__context7__query-docs"),
        "McpContext7QueryDocs_tool"
    );
}

/// Tests full request tool name transformation for Claude Code subscription.
#[tokio::test]
async fn test_request_tool_name_transformation() {
    let mut payload = serde_json::json!({
        "model": "claude-3-opus",
        "tools": [
            { "name": "read_file", "description": "Read a file" },
            { "name": "write_file", "description": "Write a file" },
            { "name": "Bash", "description": "Execute shell command" }
        ],
        "messages": [
            {
                "role": "assistant",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "tool_123",
                        "name": "read_file",
                        "input": { "path": "/test" }
                    }
                ]
            },
            {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "tool_123",
                        "tool_name": "read_file",
                        "content": "file contents"
                    }
                ]
            }
        ]
    });

    let modified = subscription_mode::transform_request_tool_names(&mut payload);
    assert!(modified, "Should indicate modifications were made");

    // Verify tool definitions were transformed
    let tools = payload["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "ReadFile_tool");
    assert_eq!(tools[1]["name"], "WriteFile_tool");
    assert_eq!(tools[2]["name"], "Bash_tool");

    // Verify tool_use in messages was transformed
    let assistant_content = payload["messages"][0]["content"].as_array().unwrap();
    assert_eq!(assistant_content[0]["name"], "ReadFile_tool");

    // Verify tool_result in messages was transformed
    let user_content = payload["messages"][1]["content"].as_array().unwrap();
    assert_eq!(user_content[0]["tool_name"], "ReadFile_tool");
}

/// Tests that transformation returns false when no changes needed.
#[tokio::test]
async fn test_request_tool_name_transformation_no_changes() {
    let mut payload = serde_json::json!({
        "model": "claude-3-opus",
        "messages": [{"role": "user", "content": "hello"}]
    });

    let modified = subscription_mode::transform_request_tool_names(&mut payload);
    assert!(
        !modified,
        "Should indicate no modifications when no tools present"
    );
}

/// Tests Anthropic OAuth token detection.
#[tokio::test]
async fn test_anthropic_oauth_token_detection() {
    // OAuth tokens have sk-ant-oat01- prefix
    assert!(subscription_mode::is_anthropic_oauth_token(
        "sk-ant-oat01-abcdef"
    ));
    assert!(subscription_mode::is_anthropic_oauth_token(
        "sk-ant-oat01-very-long-token-string"
    ));

    // API keys have different prefix
    assert!(!subscription_mode::is_anthropic_oauth_token(
        "sk-ant-api03-abcdef"
    ));

    // Other tokens are not OAuth tokens
    assert!(!subscription_mode::is_anthropic_oauth_token(
        "sk-test-token"
    ));
    assert!(!subscription_mode::is_anthropic_oauth_token("Bearer xyz"));
}

/// Tests Anthropic API key detection.
#[tokio::test]
async fn test_anthropic_api_key_detection() {
    // API keys have sk-ant-api03- prefix
    assert!(subscription_mode::is_anthropic_api_key(
        "sk-ant-api03-abcdef"
    ));

    // OAuth tokens are not API keys
    assert!(!subscription_mode::is_anthropic_api_key(
        "sk-ant-oat01-abcdef"
    ));

    // Other tokens are not API keys
    assert!(!subscription_mode::is_anthropic_api_key("sk-test-key"));
}

/// Tests session cleanup releases resources correctly.
#[tokio::test]
async fn test_session_cleanup() {
    let session_manager = SessionManager::new();

    // Create a session
    let providers = vec![ProviderDefinition {
        name: "test".to_string(),
        base_url: "https://test.example.com".to_string(),
        headers: HashMap::new(),
        auth_mode: AuthMode::OAuthSubscription,
        cloaking: false,
        browser_backend: None,
    }];

    let api_key = "cleanup-test-key";
    session_manager
        .prepare_session(api_key.to_string(), providers, vec![], "test".to_string())
        .await
        .expect("Session creation should succeed");

    // Verify session exists
    assert!(session_manager.get_session_config(api_key).await.is_some());

    // End session
    session_manager.end_session(api_key).await.expect("End session should succeed");

    // Verify session no longer exists
    assert!(session_manager.get_session_config(api_key).await.is_none());
}

/// Two sessions prepared alike are independent: one's end leaves the other.
#[tokio::test]
async fn sessions_prepared_alike_end_independently() {
    let session_manager = SessionManager::new();

    // Create two sessions with identical config
    let providers = vec![ProviderDefinition {
        name: "anthropic".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        headers: HashMap::new(),
        auth_mode: AuthMode::OAuthSubscription,
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-opus".to_string(),
    }];

    // Create first session
    session_manager
        .prepare_session(
            "session-key-1".to_string(),
            providers.clone(),
            model_mappings.clone(),
            "anthropic".to_string(),
        )
        .await
        .expect("First session should succeed");

    // Create second session with same config
    session_manager
        .prepare_session(
            "session-key-2".to_string(),
            providers.clone(),
            model_mappings.clone(),
            "anthropic".to_string(),
        )
        .await
        .expect("Second session should succeed");

    // Both sessions should be retrievable
    assert!(session_manager.get_session_config("session-key-1").await.is_some());
    assert!(session_manager.get_session_config("session-key-2").await.is_some());

    // End first session - second should still work
    session_manager.end_session("session-key-1").await.unwrap();
    assert!(session_manager.get_session_config("session-key-2").await.is_some());

    // End second session
    session_manager.end_session("session-key-2").await.unwrap();
}
