// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for request translation between different API formats
//!
//! These tests verify that request translation works correctly for all supported
//! format pairs: OpenAI Chat, OpenAI Responses, and Anthropic Messages.

use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use serde_json::json;

use crate::converters::{anthropic_to_openai, openai_to_anthropic};

/// Test simple OpenAI to Anthropic request conversion
#[test]
fn unit_request_openai_to_anthropic_simple() {
    // Create a simple OpenAI chat completion request
    let openai_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![openai::ChatCompletionRequestMessage::User(
            openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "Hello, how are you?".to_string(),
                ),
                name: None,
            },
        )],
        max_completion_tokens: Some(1024),
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(openai_request);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_request = conversion.payload;

    // Verify the converted request
    // The converter resolves the central default rather than a literal, so
    // assert the same source of truth instead of pinning a model name that
    // goes stale the next time it moves (this read "claude-3.5-sonnet-
    // 20241022" against an actual of `claude-fable-5-1`).
    assert_eq!(
        anthropic_request.model,
        ah_domain_types::model_defaults::ANTHROPIC
    );
    assert_eq!(anthropic_request.max_tokens, 1024);
    assert_eq!(anthropic_request.messages.len(), 1);
    assert!(matches!(
        anthropic_request.messages[0].role,
        anthropic::Role::User
    ));
}

/// Test OpenAI to Anthropic request conversion with tools
#[test]
fn unit_request_openai_to_anthropic_tools() {
    // Create an OpenAI request with tool definitions
    let tool = openai::ChatCompletionTool {
        r#type: openai::ChatCompletionToolType::Function,
        function: openai::FunctionObject {
            name: "get_weather".to_string(),
            description: Some("Get the weather for a location".to_string()),
            parameters: Some(json!({
                "type": "object",
                "properties": {
                    "location": {
                        "type": "string",
                        "description": "The city and state, e.g. San Francisco, CA"
                    }
                },
                "required": ["location"]
            })),
            strict: None,
        },
    };

    let openai_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![openai::ChatCompletionRequestMessage::User(
            openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "What's the weather in Boston?".to_string(),
                ),
                name: None,
            },
        )],
        tools: Some(vec![tool]),
        max_completion_tokens: Some(1024),
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(openai_request);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_request = conversion.payload;

    // Verify tool conversion
    assert!(anthropic_request.tools.is_some());
    let tools = anthropic_request.tools.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "get_weather");
    assert_eq!(
        tools[0].description,
        Some("Get the weather for a location".to_string())
    );
}

/// Test OpenAI to Anthropic request with system message
#[test]
fn unit_request_openai_to_anthropic_system() {
    let openai_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::System(
                openai::ChatCompletionRequestSystemMessage {
                    content: openai::ChatCompletionRequestSystemMessageContent::Text(
                        "You are a helpful assistant.".to_string(),
                    ),
                    name: None,
                },
            ),
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text("Hello".to_string()),
                name: None,
            }),
        ],
        max_completion_tokens: Some(1024),
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(openai_request);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_request = conversion.payload;

    // Verify system message extraction
    assert!(anthropic_request.system.is_some());
    assert_eq!(
        anthropic_request.system.unwrap(),
        "You are a helpful assistant."
    );

    // Messages should only contain the user message
    assert_eq!(anthropic_request.messages.len(), 1);
    assert!(matches!(
        anthropic_request.messages[0].role,
        anthropic::Role::User
    ));
}

/// Test OpenAI to Anthropic request with multi-turn conversation
#[test]
fn unit_request_openai_to_anthropic_multiturn() {
    let openai_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "What's 2+2?".to_string(),
                ),
                name: None,
            }),
            openai::ChatCompletionRequestMessage::Assistant(
                openai::ChatCompletionRequestAssistantMessage {
                    content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                        "2+2 equals 4.".to_string(),
                    )),
                    name: None,
                    tool_calls: None,
                    #[allow(deprecated)]
                    function_call: None,
                    refusal: None,
                    audio: None,
                },
            ),
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "What about 3+3?".to_string(),
                ),
                name: None,
            }),
        ],
        max_completion_tokens: Some(1024),
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(openai_request);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_request = conversion.payload;

    // Verify message alternation
    assert_eq!(anthropic_request.messages.len(), 3);
    assert!(matches!(
        anthropic_request.messages[0].role,
        anthropic::Role::User
    ));
    assert!(matches!(
        anthropic_request.messages[1].role,
        anthropic::Role::Assistant
    ));
    assert!(matches!(
        anthropic_request.messages[2].role,
        anthropic::Role::User
    ));
}

/// Test OpenAI to Anthropic request with tool calls
#[test]
fn unit_request_openai_to_anthropic_tool_calls() {
    let tool_call = openai::ChatCompletionMessageToolCall {
        id: "call_123".to_string(),
        r#type: openai::ChatCompletionToolType::Function,
        function: openai::FunctionCall {
            name: "get_weather".to_string(),
            arguments: r#"{"location": "Boston, MA"}"#.to_string(),
        },
    };

    let openai_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "What's the weather in Boston?".to_string(),
                ),
                name: None,
            }),
            openai::ChatCompletionRequestMessage::Assistant(
                openai::ChatCompletionRequestAssistantMessage {
                    content: None,
                    name: None,
                    tool_calls: Some(vec![tool_call]),
                    #[allow(deprecated)]
                    function_call: None,
                    refusal: None,
                    audio: None,
                },
            ),
        ],
        max_completion_tokens: Some(1024),
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(openai_request);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_request = conversion.payload;

    // Verify tool call conversion
    assert_eq!(anthropic_request.messages.len(), 2);

    let assistant_msg = &anthropic_request.messages[1];
    assert!(matches!(assistant_msg.role, anthropic::Role::Assistant));

    // Check for tool use block - content is MessageContent enum
    let has_tool_use = match &assistant_msg.content {
        anthropic::MessageContent::Blocks { content } => content.iter().any(|block| {
            matches!(block, anthropic::ContentBlock::ToolUse { id, name, .. }
                    if id == "call_123" && name == "get_weather")
        }),
        _ => false,
    };
    assert!(has_tool_use, "Should contain tool use block");
}

/// Test OpenAI to Anthropic request with tool results
#[test]
fn unit_request_openai_to_anthropic_tool_results() {
    let openai_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "What's the weather in Boston?".to_string(),
                ),
                name: None,
            }),
            openai::ChatCompletionRequestMessage::Assistant(
                openai::ChatCompletionRequestAssistantMessage {
                    content: None,
                    name: None,
                    tool_calls: Some(vec![openai::ChatCompletionMessageToolCall {
                        id: "call_123".to_string(),
                        r#type: openai::ChatCompletionToolType::Function,
                        function: openai::FunctionCall {
                            name: "get_weather".to_string(),
                            arguments: r#"{"location": "Boston, MA"}"#.to_string(),
                        },
                    }]),
                    #[allow(deprecated)]
                    function_call: None,
                    refusal: None,
                    audio: None,
                },
            ),
            openai::ChatCompletionRequestMessage::Tool(openai::ChatCompletionRequestToolMessage {
                content: openai::ChatCompletionRequestToolMessageContent::Text(
                    "The weather in Boston is 72°F and sunny.".to_string(),
                ),
                tool_call_id: "call_123".to_string(),
            }),
        ],
        max_completion_tokens: Some(1024),
        ..Default::default()
    };

    // Convert to Anthropic format
    let result = openai_to_anthropic::convert_request(openai_request);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_request = conversion.payload;

    // Verify tool result conversion
    assert_eq!(anthropic_request.messages.len(), 3);

    let tool_result_msg = &anthropic_request.messages[2];
    // Check that it's a user message (tool results go in user messages)
    assert!(matches!(tool_result_msg.role, anthropic::Role::User));

    // Check for tool result block - content is MessageContent enum
    let has_tool_result = match &tool_result_msg.content {
        anthropic::MessageContent::Blocks { content } => content.iter().any(|block| {
            matches!(block, anthropic::ContentBlock::ToolResult { tool_use_id, content }
                    if tool_use_id == "call_123" && content.contains("72°F"))
        }),
        _ => false,
    };
    assert!(has_tool_result, "Should contain tool result block");
}

/// Test Anthropic to OpenAI request conversion (basic)
#[test]
fn unit_request_anthropic_to_openai_simple() {
    // Note: The existing converters don't have an anthropic_to_openai::convert_request
    // This test documents that we need to implement it or use existing response converters
    // For now, we'll test the response conversion which exists

    // Create a simple Anthropic response
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_123".to_string(),
        model: "claude-3.5-sonnet-20241022".to_string(),
        role: anthropic::Role::Assistant,
        content: vec![anthropic::ContentBlock::text(
            "Hello! I'm doing well, thanks for asking.".to_string(),
        )],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        type_: "message".to_string(),
        usage: anthropic::Usage {
            input_tokens: 10,
            output_tokens: 15,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let openai_response = conversion.payload;

    // Verify the converted response
    assert_eq!(openai_response.choices.len(), 1);
    assert_eq!(
        openai_response.choices[0].message.role,
        openai::Role::Assistant
    );
    assert!(openai_response.choices[0].message.content.is_some());
    assert_eq!(
        openai_response.choices[0].message.content.as_ref().unwrap(),
        "Hello! I'm doing well, thanks for asking."
    );
}
