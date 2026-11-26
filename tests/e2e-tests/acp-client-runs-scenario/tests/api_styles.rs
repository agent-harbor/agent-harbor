// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! API style verification tests (M15, M16, M17).
//!
//! These tests verify that the LLM API Proxy correctly handles different API formats:
//! - M15: OpenAI API style (tool_calls array, streaming deltas, token usage)
//! - M16: Anthropic API style (tool_use blocks, thinking blocks, streaming events)
//! - M17: Bidirectional translation (OpenAI ↔ Anthropic)
//!
//! Unlike the other tests in this suite that test full ACP integration, these tests
//! focus on the proxy's API conversion layer using the converter test infrastructure
//! from crates/llm-api-proxy/tests/.

use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use llm_api_proxy::converters::{anthropic_to_openai, openai_to_anthropic};
use serde_json::json;

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

// ============================================================================
// M15: OpenAI API Style Verification
// ============================================================================

/// Verifies OpenAI tool_calls array converts to Anthropic tool_use blocks.
#[test]
fn test_openai_tool_calls_array_format() {
    init();
    tracing::info!("M15: Testing OpenAI tool_calls array format");

    // Create an OpenAI request with tool calls
    let request = openai::CreateChatCompletionRequest {
        model: "gpt-4o-mini".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "List files in /tmp".to_string(),
                ),
                name: None,
            }),
            openai::ChatCompletionRequestMessage::Assistant(
                openai::ChatCompletionRequestAssistantMessage {
                    content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                        "I'll list the files for you.".to_string(),
                    )),
                    tool_calls: Some(vec![openai::ChatCompletionMessageToolCall {
                        id: "call_abc123".to_string(),
                        r#type: openai::ChatCompletionToolType::Function,
                        function: openai::FunctionCall {
                            name: "execute_bash".to_string(),
                            arguments: json!({"command": "ls /tmp"}).to_string(),
                        },
                    }]),
                    ..Default::default()
                },
            ),
        ],
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(request);
    assert!(
        result.is_ok(),
        "Failed to convert OpenAI request: {:?}",
        result.err()
    );

    let conversion = result.unwrap();
    let params = conversion.payload;

    // Verify the conversion
    assert!(
        params.messages.len() >= 2,
        "Should have at least user and assistant messages"
    );

    // Find the assistant message with tool use
    let assistant_msg = params
        .messages
        .iter()
        .find(|m| matches!(m.role, anthropic::Role::Assistant))
        .expect("Should have assistant message");

    // Verify tool use block exists
    let has_tool_use = match &assistant_msg.content {
        anthropic::MessageContent::Blocks { content } => content
            .iter()
            .any(|block| matches!(block, anthropic::ContentBlock::ToolUse { .. })),
        _ => false,
    };

    assert!(
        has_tool_use,
        "Assistant message should contain ToolUse block"
    );

    tracing::info!("✓ OpenAI tool_calls array correctly converted to Anthropic tool_use blocks");
}

/// Verifies multiple OpenAI parallel tool calls convert correctly.
#[test]
fn test_openai_parallel_tool_calls() {
    init();
    tracing::info!("M15: Testing OpenAI parallel tool calls");

    // Create an OpenAI request with multiple parallel tool calls
    let request = openai::CreateChatCompletionRequest {
        model: "gpt-4o-mini".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "Check files in /tmp and /home".to_string(),
                ),
                name: None,
            }),
            openai::ChatCompletionRequestMessage::Assistant(
                openai::ChatCompletionRequestAssistantMessage {
                    content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                        "I'll check both directories.".to_string(),
                    )),
                    tool_calls: Some(vec![
                        openai::ChatCompletionMessageToolCall {
                            id: "call_1".to_string(),
                            r#type: openai::ChatCompletionToolType::Function,
                            function: openai::FunctionCall {
                                name: "execute_bash".to_string(),
                                arguments: json!({"command": "ls /tmp"}).to_string(),
                            },
                        },
                        openai::ChatCompletionMessageToolCall {
                            id: "call_2".to_string(),
                            r#type: openai::ChatCompletionToolType::Function,
                            function: openai::FunctionCall {
                                name: "execute_bash".to_string(),
                                arguments: json!({"command": "ls /home"}).to_string(),
                            },
                        },
                    ]),
                    ..Default::default()
                },
            ),
        ],
        ..Default::default()
    };

    let result = openai_to_anthropic::convert_request(request);
    assert!(result.is_ok(), "Failed to convert parallel tool calls");

    let params = result.unwrap().payload;

    // Find assistant message with multiple tool uses
    let assistant_msg = params
        .messages
        .iter()
        .find(|m| matches!(m.role, anthropic::Role::Assistant))
        .expect("Should have assistant message");

    let tool_use_count = match &assistant_msg.content {
        anthropic::MessageContent::Blocks { content } => content
            .iter()
            .filter(|b| matches!(b, anthropic::ContentBlock::ToolUse { .. }))
            .count(),
        _ => 0,
    };

    assert_eq!(
        tool_use_count, 2,
        "Should have 2 tool use blocks for parallel calls"
    );

    tracing::info!(
        "✓ OpenAI parallel tool calls correctly converted to multiple Anthropic tool_use blocks"
    );
}

/// Verifies OpenAI streaming deltas convert to Anthropic ContentBlockDelta.
#[test]
fn test_openai_streaming_delta_format() {
    init();
    tracing::info!("M15: Testing OpenAI streaming delta format");

    // Create an OpenAI streaming chunk
    #[allow(deprecated)]
    let chunk = openai::CreateChatCompletionStreamResponse {
        id: "chunk_1".to_string(),
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: openai::ChatCompletionStreamResponseDelta {
                content: Some("Hello ".to_string()),
                tool_calls: None,
                role: Some(openai::Role::Assistant),
                refusal: None,
                function_call: None,
            },
            finish_reason: None,
            logprobs: None,
        }],
        created: chrono::Utc::now().timestamp() as u32,
        model: "gpt-4o-mini".to_string(),
        service_tier: None,
        system_fingerprint: None,
        object: "chat.completion.chunk".to_string(),
        usage: None,
    };

    // Convert to Anthropic streaming event
    let result = openai_to_anthropic::convert_stream_chunk(chunk);
    assert!(result.is_ok(), "Failed to convert streaming chunk");

    let conversion = result.unwrap();
    assert!(conversion.is_some(), "Should produce an Anthropic event");

    let event = conversion.unwrap().payload;

    // Verify it's a content block delta event
    let is_content_delta = matches!(event, anthropic::StreamEvent::ContentBlockDelta { .. });
    assert!(is_content_delta, "Should produce ContentBlockDelta event");

    tracing::info!("✓ OpenAI streaming deltas correctly converted to Anthropic ContentBlockDelta");
}

/// Verifies token usage is correctly converted between API formats.
#[test]
fn test_openai_token_usage_format() {
    init();
    tracing::info!("M15: Testing OpenAI token usage format");

    // Create an Anthropic response with usage stats
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_123".to_string(),
        model: "claude-3-haiku-20240307".to_string(),
        role: anthropic::Role::Assistant,
        content: vec![anthropic::ContentBlock::text("Hello, how can I help?")],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        type_: "message".to_string(),
        usage: anthropic::Usage {
            input_tokens: 10,
            output_tokens: 8,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Failed to convert response");

    let openai_response = result.unwrap().payload;

    // Verify usage is present and correctly converted
    assert!(
        openai_response.usage.is_some(),
        "Should have usage information"
    );

    let usage = openai_response.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 10, "Prompt tokens should match");
    assert_eq!(usage.completion_tokens, 8, "Completion tokens should match");
    assert_eq!(
        usage.total_tokens, 18,
        "Total tokens should be sum of input + output"
    );

    tracing::info!("✓ Token usage correctly converted between Anthropic and OpenAI formats");
}

// ============================================================================
// M16: Anthropic API Style Verification
// ============================================================================

/// Verifies Anthropic tool_use blocks convert to OpenAI tool_calls.
#[test]
fn test_anthropic_tool_use_blocks() {
    init();
    tracing::info!("M16: Testing Anthropic tool_use content blocks");

    // Create an Anthropic response with tool use
    let response = anthropic::CreateMessageResponse {
        id: "msg_123".to_string(),
        model: "claude-3-haiku-20240307".to_string(),
        role: anthropic::Role::Assistant,
        content: vec![
            anthropic::ContentBlock::text("I'll read that file for you."),
            anthropic::ContentBlock::ToolUse {
                id: "tool_xyz".to_string(),
                name: "read_file".to_string(),
                input: json!({"path": "/tmp/test.txt"}),
            },
        ],
        stop_reason: Some(anthropic::StopReason::ToolUse),
        stop_sequence: None,
        type_: "message".to_string(),
        usage: anthropic::Usage {
            input_tokens: 100,
            output_tokens: 50,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(response);
    assert!(result.is_ok(), "Failed to convert Anthropic response");

    let openai_response = result.unwrap().payload;

    // Verify the response structure
    assert_eq!(openai_response.choices.len(), 1, "Should have one choice");

    let choice = &openai_response.choices[0];
    assert_eq!(choice.message.role, openai::Role::Assistant);

    // Verify tool calls array is populated
    assert!(
        choice.message.tool_calls.is_some(),
        "Should have tool_calls"
    );

    let tool_calls = choice.message.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1, "Should have one tool call");
    assert_eq!(tool_calls[0].function.name, "read_file");

    // Verify finish reason
    assert_eq!(choice.finish_reason, Some(openai::FinishReason::ToolCalls));

    tracing::info!("✓ Anthropic tool_use blocks correctly converted to OpenAI tool_calls");
}

/// Verifies Anthropic thinking blocks convert to OpenAI content deltas.
#[test]
fn test_anthropic_thinking_blocks() {
    init();
    tracing::info!("M16: Testing Anthropic thinking blocks");

    // Create streaming event with thinking content
    let thinking_event = anthropic::StreamEvent::ContentBlockDelta {
        index: 0,
        delta: anthropic::ContentBlockDelta::TextDelta {
            text: "Let me think about this...".to_string(),
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_stream_chunk(thinking_event);
    assert!(result.is_ok(), "Failed to convert thinking block");

    let conversion = result.unwrap();
    assert!(conversion.is_some(), "Should produce OpenAI chunk");

    let chunk = conversion.unwrap().payload;

    // Verify the chunk has content delta
    assert!(!chunk.choices.is_empty(), "Should have choices");
    let delta = &chunk.choices[0].delta;
    assert!(delta.content.is_some(), "Should have content in delta");

    tracing::info!("✓ Anthropic thinking blocks correctly converted to OpenAI content deltas");
}

/// Verifies Anthropic streaming events are handled without errors.
#[test]
fn test_anthropic_streaming_events() {
    init();
    tracing::info!("M16: Testing Anthropic streaming event format");

    // Test different Anthropic streaming events
    let events = vec![
        anthropic::StreamEvent::MessageStart {
            message: anthropic::MessageStartContent {
                id: "msg_1".to_string(),
                model: "claude-3-haiku-20240307".to_string(),
                role: anthropic::Role::Assistant,
                content: vec![],
                stop_reason: None,
                stop_sequence: None,
                type_: "message".to_string(),
                usage: anthropic::Usage {
                    input_tokens: 10,
                    output_tokens: 0,
                },
            },
        },
        anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::TextDelta {
                text: "Hello".to_string(),
            },
        },
        anthropic::StreamEvent::MessageDelta {
            delta: anthropic::MessageDeltaContent {
                stop_reason: Some(anthropic::StopReason::EndTurn),
                stop_sequence: None,
            },
            usage: Some(anthropic::StreamUsage {
                input_tokens: 0,
                output_tokens: 5,
            }),
        },
    ];

    for event in events {
        let result = anthropic_to_openai::convert_stream_chunk(event);
        // Not all events produce OpenAI chunks (e.g., MessageStart might not)
        // but the conversion should not error
        assert!(result.is_ok(), "Stream event conversion should not error");
    }

    tracing::info!("✓ Anthropic streaming events handled correctly");
}

/// Verifies token usage is preserved during Anthropic response conversion.
#[test]
fn test_anthropic_cache_tokens() {
    init();
    tracing::info!("M16: Testing Anthropic cache token handling");

    // Note: The current SDK doesn't expose cache tokens in the public API,
    // but we verify that regular token usage is preserved
    let response = anthropic::CreateMessageResponse {
        id: "msg_123".to_string(),
        model: "claude-3-haiku-20240307".to_string(),
        role: anthropic::Role::Assistant,
        content: vec![anthropic::ContentBlock::text("Cached response")],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        type_: "message".to_string(),
        usage: anthropic::Usage {
            input_tokens: 1000, // Would include cache hits in real usage
            output_tokens: 50,
        },
    };

    let result = anthropic_to_openai::convert_response(response);
    assert!(result.is_ok(), "Should handle token conversion");

    let openai_response = result.unwrap().payload;
    let usage = openai_response.usage.expect("Should have usage");

    // Verify tokens are preserved
    assert_eq!(usage.prompt_tokens, 1000);
    assert_eq!(usage.completion_tokens, 50);

    tracing::info!("✓ Token usage correctly preserved (cache tokens would be in extensions)");
}

// ============================================================================
// M17: Bidirectional API Translation
// ============================================================================

/// Tests round-trip conversion preserves data: OpenAI to Anthropic to OpenAI.
#[test]
fn test_openai_to_anthropic_to_openai_round_trip() {
    init();
    tracing::info!("M17: Testing OpenAI → Anthropic → OpenAI round trip");

    // Start with an OpenAI request
    let original_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o-mini".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::System(
                openai::ChatCompletionRequestSystemMessage {
                    content: openai::ChatCompletionRequestSystemMessageContent::Text(
                        "You are a helpful assistant".to_string(),
                    ),
                    name: None,
                },
            ),
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "Hello!".to_string(),
                ),
                name: None,
            }),
        ],
        max_completion_tokens: Some(100),
        ..Default::default()
    };

    // Convert to Anthropic
    let anthropic_result = openai_to_anthropic::convert_request(original_request);
    assert!(
        anthropic_result.is_ok(),
        "OpenAI → Anthropic conversion failed"
    );

    let anthropic_params = anthropic_result.unwrap().payload;

    // Verify Anthropic format
    assert!(
        anthropic_params.system.is_some(),
        "System message should be preserved"
    );
    assert!(
        !anthropic_params.messages.is_empty(),
        "Should have messages"
    );
    assert_eq!(
        anthropic_params.max_tokens, 100,
        "Max tokens should be preserved"
    );

    // Create a mock Anthropic response
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_123".to_string(),
        model: anthropic_params.model.clone(),
        role: anthropic::Role::Assistant,
        content: vec![anthropic::ContentBlock::text("Hi there!")],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        type_: "message".to_string(),
        usage: anthropic::Usage {
            input_tokens: 20,
            output_tokens: 5,
        },
    };

    // Convert response back to OpenAI
    let openai_result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(
        openai_result.is_ok(),
        "Anthropic → OpenAI conversion failed"
    );

    let openai_response = openai_result.unwrap().payload;

    // Verify OpenAI format
    assert!(!openai_response.choices.is_empty(), "Should have choices");
    assert_eq!(
        openai_response.choices[0].message.role,
        openai::Role::Assistant
    );
    assert_eq!(
        openai_response.choices[0].finish_reason,
        Some(openai::FinishReason::Stop)
    );

    tracing::info!("✓ Round trip OpenAI → Anthropic → OpenAI preserves essential information");
}

/// Tests round-trip conversion preserves data: Anthropic to OpenAI to Anthropic.
#[test]
fn test_anthropic_to_openai_to_anthropic_round_trip() {
    init();
    tracing::info!("M17: Testing Anthropic → OpenAI → Anthropic round trip");

    // Start with an Anthropic response
    let original_response = anthropic::CreateMessageResponse {
        id: "msg_original".to_string(),
        model: "claude-3-haiku-20240307".to_string(),
        role: anthropic::Role::Assistant,
        content: vec![
            anthropic::ContentBlock::text("I'll help with that."),
            anthropic::ContentBlock::ToolUse {
                id: "tool_1".to_string(),
                name: "search".to_string(),
                input: json!({"query": "test"}),
            },
        ],
        stop_reason: Some(anthropic::StopReason::ToolUse),
        stop_sequence: None,
        type_: "message".to_string(),
        usage: anthropic::Usage {
            input_tokens: 50,
            output_tokens: 25,
        },
    };

    // Convert to OpenAI
    let openai_result = anthropic_to_openai::convert_response(original_response);
    assert!(
        openai_result.is_ok(),
        "Anthropic → OpenAI conversion failed"
    );

    let openai_response = openai_result.unwrap().payload;

    // Verify conversion
    assert!(!openai_response.choices.is_empty());
    assert!(openai_response.choices[0].message.tool_calls.is_some());

    // Convert back to Anthropic
    let back_to_anthropic = anthropic_to_openai::convert_response_to_anthropic(openai_response);
    assert!(
        back_to_anthropic.is_ok(),
        "OpenAI → Anthropic conversion failed"
    );

    let anthropic_again = back_to_anthropic.unwrap().payload;

    // Verify essential information is preserved
    assert!(
        !anthropic_again.content.is_empty(),
        "Should have content blocks"
    );

    let has_tool_use = anthropic_again
        .content
        .iter()
        .any(|b| matches!(b, anthropic::ContentBlock::ToolUse { .. }));
    assert!(has_tool_use, "Tool use should be preserved in round trip");

    tracing::info!("✓ Round trip Anthropic → OpenAI → Anthropic preserves essential information");
}

/// Verifies tool schemas translate correctly between OpenAI and Anthropic.
#[test]
fn test_tool_schema_translation() {
    init();
    tracing::info!("M17: Testing tool schema translation");

    // Create OpenAI request with tool definitions
    let request = openai::CreateChatCompletionRequest {
        model: "gpt-4o-mini".to_string(),
        messages: vec![openai::ChatCompletionRequestMessage::User(
            openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "Run a command".to_string(),
                ),
                name: None,
            },
        )],
        tools: Some(vec![openai::ChatCompletionTool {
            r#type: openai::ChatCompletionToolType::Function,
            function: openai::FunctionObject {
                name: "execute_command".to_string(),
                description: Some("Execute a shell command".to_string()),
                parameters: Some(json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "The command to execute"
                        }
                    },
                    "required": ["command"]
                })),
                strict: None,
            },
        }]),
        ..Default::default()
    };

    // Convert to Anthropic
    let result = openai_to_anthropic::convert_request(request);
    assert!(result.is_ok(), "Tool schema conversion failed");

    let anthropic_params = result.unwrap().payload;

    // Verify tools are converted
    assert!(anthropic_params.tools.is_some(), "Tools should be present");
    let tools = anthropic_params.tools.unwrap();
    assert!(!tools.is_empty(), "Should have tool definitions");

    // Verify tool structure
    let tool = &tools[0];
    assert_eq!(tool.name, "execute_command");
    assert!(tool.description.is_some());
    // Input schema should be preserved
    assert!(tool.input_schema.get("properties").is_some());

    tracing::info!("✓ Tool schemas correctly translated between OpenAI and Anthropic formats");
}

/// Verifies streaming translation preserves accumulated content.
#[test]
fn test_streaming_translation_fidelity() {
    init();
    tracing::info!("M17: Testing streaming translation fidelity");

    // Test that streaming chunks maintain content integrity through translation
    let openai_chunks = vec![
        create_openai_chunk("Hello", false),
        create_openai_chunk(" there", false),
        create_openai_chunk("!", true),
    ];

    let mut accumulated = String::new();

    for chunk in openai_chunks {
        let result = openai_to_anthropic::convert_stream_chunk(chunk);
        assert!(result.is_ok(), "Chunk conversion failed");

        if let Some(conversion) = result.unwrap() {
            let event = conversion.payload;

            // Extract text from Anthropic event
            if let anthropic::StreamEvent::ContentBlockDelta {
                delta: anthropic::ContentBlockDelta::TextDelta { text },
                ..
            } = &event
            {
                accumulated.push_str(text);
            }
        }
    }

    assert_eq!(
        accumulated, "Hello there!",
        "Streaming content should be preserved"
    );

    tracing::info!("✓ Streaming translation preserves content fidelity");
}

/// Documents Grok Build CLI OpenAI-compatible scenario proxy style (M20).
///
/// Grok routes to xAI's CLI chat proxy in production, but the scenario proxy
/// contract is OpenAI-compatible (`/v1/responses` and `/v1/chat/completions`)
/// with Grok-native API tool names (`read_file`, `write`,
/// `run_terminal_command`, …). The proxy keeps PascalCase/display-name aliases
/// valid for archived requests and session-file comparison.
#[test]
fn test_grok_openai_tool_call_format() {
    init();
    tracing::info!("M20: Grok uses OpenAI-compatible scenario proxy tool_calls");

    use acp_client_runs_scenario::{agent_types::AgentType, config_gen::ApiStyle};
    use llm_api_proxy::scenario::tool_profiles::{AgentSoftware, ToolProfiles};
    use std::collections::HashMap;

    assert_eq!(
        AgentType::Grok.preferred_api_style(),
        ApiStyle::OpenAi,
        "Grok scenario proxy traffic must use OpenAI-compatible playback"
    );
    assert_eq!(
        AgentType::Grok.proxy_agent_type(),
        "grok",
        "Grok must use its own scenario tool profile, not Codex's"
    );

    let profiles = ToolProfiles::new();
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "Read"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "Shell"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "read_file"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "write"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "search_replace"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "run_terminal_command"));

    let args: HashMap<String, serde_yaml::Value> =
        [("file_path", "config.json"), ("path", "config.json")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), serde_yaml::Value::String(v.to_string())))
            .collect();

    let call = profiles
        .map_tool_call(AgentSoftware::Grok, "readFile", &args)
        .expect("readFile should map to Grok read_file");
    assert_eq!(call.name, "read_file");
    assert_eq!(
        call.args["target_file"],
        serde_yaml::Value::String("config.json".to_string())
    );
    assert!(
        !call.args.contains_key("path"),
        "Grok read_file uses native `target_file`, not generic `path`"
    );

    tracing::info!("✓ Grok tool profile maps scenario readFile → read_file");
}

/// Documents MiniMax Code's Anthropic-compatible scenario proxy style (MiniMax
/// Code campaign M20).
///
/// MiniMax Code speaks Anthropic Messages to the custom provider the adapter
/// writes (`POST <baseURL>/v1/messages`, specs/3rd-Party-Agents/MiniMax-Code.md
/// § Measured behaviour), with its own lower-case tool names (`read`,
/// `write`, `edit`, `bash`, …) and argument keys (`path`, not `file_path`).
#[test]
fn test_minimax_code_anthropic_tool_call_format() {
    init();
    tracing::info!("M20: MiniMax Code uses Anthropic-compatible scenario proxy tool_use");

    use acp_client_runs_scenario::{agent_types::AgentType, config_gen::ApiStyle};
    use llm_api_proxy::scenario::tool_profiles::{AgentSoftware, ToolProfiles};
    use std::collections::HashMap;

    assert_eq!(
        AgentType::MinimaxCode.preferred_api_style(),
        ApiStyle::Anthropic,
        "MiniMax Code scenario proxy traffic must use Anthropic-compatible playback"
    );
    assert_eq!(
        AgentType::MinimaxCode.proxy_agent_type(),
        "minimax-code",
        "MiniMax Code must use its own scenario tool profile"
    );

    let profiles = ToolProfiles::new();
    for tool in ["read", "write", "edit", "bash", "grep", "glob", "ask_user"] {
        assert!(
            profiles.is_valid_tool(AgentSoftware::MinimaxCode, tool),
            "MiniMax Code declares {tool}"
        );
    }

    let args: HashMap<String, serde_yaml::Value> = [("file_path", "config.json")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), serde_yaml::Value::String(v.to_string())))
        .collect();
    let call = profiles
        .map_tool_call(AgentSoftware::MinimaxCode, "readFile", &args)
        .expect("readFile should map to MiniMax Code read");
    assert_eq!(call.name, "read");
    assert!(
        call.args["path"].as_str().is_some_and(|path| path.ends_with("config.json")),
        "MiniMax Code read takes `path`: {:?}",
        call.args
    );
    assert!(
        !call.args.contains_key("file_path"),
        "MiniMax Code read uses `path`, not `file_path`"
    );

    tracing::info!("✓ MiniMax Code tool profile maps scenario readFile → read");
}

// Helper function to create OpenAI streaming chunks
#[allow(deprecated)]
fn create_openai_chunk(
    content: &str,
    is_final: bool,
) -> openai::CreateChatCompletionStreamResponse {
    openai::CreateChatCompletionStreamResponse {
        id: format!("chunk_{}", uuid::Uuid::new_v4()),
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: openai::ChatCompletionStreamResponseDelta {
                content: Some(content.to_string()),
                tool_calls: None,
                role: if content == "Hello" {
                    Some(openai::Role::Assistant)
                } else {
                    None
                },
                refusal: None,
                function_call: None,
            },
            finish_reason: if is_final {
                Some(openai::FinishReason::Stop)
            } else {
                None
            },
            logprobs: None,
        }],
        created: chrono::Utc::now().timestamp() as u32,
        model: "gpt-4o-mini".to_string(),
        service_tier: None,
        system_fingerprint: None,
        object: "chat.completion.chunk".to_string(),
        usage: None,
    }
}
