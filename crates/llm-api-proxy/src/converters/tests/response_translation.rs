// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for non-streaming response translation between different API formats
//!
//! These tests verify that response generation and translation works correctly
//! for all supported format pairs. Focus is on non-streaming responses to
//! establish correct response structure before tackling streaming complexity.

use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use serde_json::json;

use crate::converters::anthropic_to_openai;
use crate::translation_common::{ApiFormat, map_stop_reason};

/// Test generating a valid OpenAI Chat response
///
/// Verifies that we can construct a well-formed OpenAI Chat Completion response
/// with the correct structure, ID format, and required fields.
#[test]
fn unit_response_openai_generation() {
    // Create a simple OpenAI chat completion response
    let response = openai::CreateChatCompletionResponse {
        id: "chatcmpl-123456".to_string(),
        object: "chat.completion".to_string(),
        created: 1234567890,
        model: "gpt-4o".to_string(),
        choices: vec![openai::ChatChoice {
            index: 0,
            #[allow(deprecated)]
            message: openai::ChatCompletionResponseMessage {
                role: openai::Role::Assistant,
                content: Some("Hello! How can I help you today?".to_string()),
                refusal: None,
                tool_calls: None,
                function_call: None,
                audio: None,
            },
            finish_reason: Some(openai::FinishReason::Stop),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 10,
            completion_tokens: 8,
            total_tokens: 18,
            ..Default::default()
        }),
        system_fingerprint: None,
        service_tier: None,
    };

    // Verify response structure
    assert!(
        response.id.starts_with("chatcmpl-"),
        "OpenAI Chat ID should start with 'chatcmpl-'"
    );
    assert_eq!(response.object, "chat.completion");
    assert_eq!(response.choices.len(), 1);
    assert_eq!(response.choices[0].index, 0);
    assert!(response.choices[0].message.content.is_some());
    assert!(response.usage.is_some());

    let usage = response.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 8);
    assert_eq!(usage.total_tokens, 18);
}

/// Test generating a valid Anthropic response
///
/// Verifies that we can construct a well-formed Anthropic Messages response
/// with the correct structure, ID format, and required fields.
#[test]
fn unit_response_anthropic_generation() {
    // Create a simple Anthropic message response
    let response = anthropic::CreateMessageResponse {
        id: "msg_abc123".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![anthropic::ContentBlock::Text {
            text: "Hello! How can I assist you today?".to_string(),
        }],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 12,
            output_tokens: 9,
        },
    };

    // Verify response structure
    assert!(
        response.id.starts_with("msg_"),
        "Anthropic message ID should start with 'msg_'"
    );
    assert_eq!(response.type_, "message");
    assert!(matches!(response.role, anthropic::Role::Assistant));
    assert_eq!(response.content.len(), 1);

    // Verify content is text
    match &response.content[0] {
        anthropic::ContentBlock::Text { text } => {
            assert!(!text.is_empty());
        }
        _ => panic!("Expected text content block"),
    }

    // Verify usage
    assert_eq!(response.usage.input_tokens, 12);
    assert_eq!(response.usage.output_tokens, 9);
}

/// Test tool calls formatted correctly in all formats
///
/// Verifies that tool calls are properly structured in both OpenAI and Anthropic
/// response formats, with correct IDs, names, and arguments.
#[test]
fn unit_response_tool_calls_all_formats() {
    // OpenAI format with tool call
    let openai_response = openai::CreateChatCompletionResponse {
        id: "chatcmpl-tool123".to_string(),
        object: "chat.completion".to_string(),
        created: 1234567890,
        model: "gpt-4o".to_string(),
        choices: vec![openai::ChatChoice {
            index: 0,
            #[allow(deprecated)]
            message: openai::ChatCompletionResponseMessage {
                role: openai::Role::Assistant,
                content: None,
                refusal: None,
                tool_calls: Some(vec![openai::ChatCompletionMessageToolCall {
                    id: "call_abc123".to_string(),
                    r#type: openai::ChatCompletionToolType::Function,
                    function: openai::FunctionCall {
                        name: "get_weather".to_string(),
                        arguments: r#"{"location": "San Francisco, CA"}"#.to_string(),
                    },
                }]),
                function_call: None,
                audio: None,
            },
            finish_reason: Some(openai::FinishReason::ToolCalls),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 50,
            completion_tokens: 20,
            total_tokens: 70,
            ..Default::default()
        }),
        system_fingerprint: None,
        service_tier: None,
    };

    // Verify OpenAI tool call structure
    assert!(openai_response.choices[0].message.tool_calls.is_some());
    let tool_calls = openai_response.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "call_abc123");
    assert_eq!(tool_calls[0].function.name, "get_weather");
    assert!(matches!(
        openai_response.choices[0].finish_reason,
        Some(openai::FinishReason::ToolCalls)
    ));

    // Anthropic format with tool use
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_tool456".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![anthropic::ContentBlock::ToolUse {
            id: "toolu_xyz789".to_string(),
            name: "get_weather".to_string(),
            input: json!({
                "location": "San Francisco, CA"
            }),
        }],
        stop_reason: Some(anthropic::StopReason::ToolUse),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 50,
            output_tokens: 20,
        },
    };

    // Verify Anthropic tool use structure
    assert_eq!(anthropic_response.content.len(), 1);
    match &anthropic_response.content[0] {
        anthropic::ContentBlock::ToolUse { id, name, input } => {
            assert_eq!(id, "toolu_xyz789");
            assert_eq!(name, "get_weather");
            assert!(input.is_object());
        }
        _ => panic!("Expected ToolUse content block"),
    }
    assert!(matches!(
        anthropic_response.stop_reason,
        Some(anthropic::StopReason::ToolUse)
    ));
}

/// Test stop reason mapping between formats
///
/// Verifies that stop reasons are correctly mapped according to the
/// specification table:
///
/// | Semantic      | OpenAI Chat     | Anthropic    |
/// |---------------|-----------------|--------------|
/// | Normal end    | `stop`          | `end_turn`   |
/// | Token limit   | `length`        | `max_tokens` |
/// | Tool use      | `tool_calls`    | `tool_use`   |
/// | Content filter| `content_filter`| N/A          |
#[test]
fn unit_response_stop_reason_mapping() {
    // Test OpenAI to Anthropic stop reason mappings
    assert_eq!(
        map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "stop"),
        "end_turn"
    );
    assert_eq!(
        map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "length"),
        "max_tokens"
    );
    assert_eq!(
        map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "tool_calls"),
        "tool_use"
    );
    assert_eq!(
        map_stop_reason(
            ApiFormat::OpenAIChat,
            ApiFormat::Anthropic,
            "content_filter"
        ),
        "end_turn" // Anthropic doesn't have content_filter, maps to end_turn
    );

    // Test Anthropic to OpenAI stop reason mappings
    assert_eq!(
        map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "end_turn"),
        "stop"
    );
    assert_eq!(
        map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "max_tokens"),
        "length"
    );
    assert_eq!(
        map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "tool_use"),
        "tool_calls"
    );

    // Test stop_sequence also maps to stop
    assert_eq!(
        map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "stop_sequence"),
        "stop"
    );
}

/// Test OpenAI to Anthropic response conversion (simple text)
///
/// Verifies that a simple text response converts correctly from OpenAI
/// to Anthropic format, preserving content and metadata.
#[test]
fn unit_response_openai_to_anthropic_simple() {
    let openai_response = openai::CreateChatCompletionResponse {
        id: "chatcmpl-simple123".to_string(),
        object: "chat.completion".to_string(),
        created: 1234567890,
        model: "gpt-4o".to_string(),
        choices: vec![openai::ChatChoice {
            index: 0,
            #[allow(deprecated)]
            message: openai::ChatCompletionResponseMessage {
                role: openai::Role::Assistant,
                content: Some("This is a simple response.".to_string()),
                refusal: None,
                tool_calls: None,
                function_call: None,
                audio: None,
            },
            finish_reason: Some(openai::FinishReason::Stop),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 15,
            completion_tokens: 6,
            total_tokens: 21,
            ..Default::default()
        }),
        system_fingerprint: None,
        service_tier: None,
    };

    // Convert to Anthropic format
    let result = anthropic_to_openai::convert_response_to_anthropic(openai_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let anthropic_response = conversion.payload;

    // Verify conversion
    assert!(matches!(
        anthropic_response.role,
        anthropic::Role::Assistant
    ));
    assert_eq!(anthropic_response.content.len(), 1);

    match &anthropic_response.content[0] {
        anthropic::ContentBlock::Text { text } => {
            assert_eq!(text, "This is a simple response.");
        }
        _ => panic!("Expected text content block"),
    }

    // Verify stop reason conversion
    assert!(matches!(
        anthropic_response.stop_reason,
        Some(anthropic::StopReason::EndTurn)
    ));

    // Verify usage conversion
    assert_eq!(anthropic_response.usage.input_tokens, 15);
    assert_eq!(anthropic_response.usage.output_tokens, 6);
}

/// Test Anthropic to OpenAI response conversion (simple text)
///
/// Verifies that a simple text response converts correctly from Anthropic
/// to OpenAI format, preserving content and metadata.
#[test]
fn unit_response_anthropic_to_openai_simple() {
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_simple456".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![anthropic::ContentBlock::Text {
            text: "This is a simple Anthropic response.".to_string(),
        }],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 20,
            output_tokens: 7,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let openai_response = conversion.payload;

    // Verify conversion
    assert!(openai_response.id.starts_with("chatcmpl-"));
    assert_eq!(openai_response.object, "chat.completion");
    assert_eq!(openai_response.choices.len(), 1);
    assert_eq!(
        openai_response.choices[0].message.role,
        openai::Role::Assistant
    );
    assert_eq!(
        openai_response.choices[0].message.content.as_ref().unwrap(),
        "This is a simple Anthropic response."
    );

    // Verify stop reason conversion
    assert_eq!(
        openai_response.choices[0].finish_reason,
        Some(openai::FinishReason::Stop)
    );

    // Verify usage conversion
    let usage = openai_response.usage.as_ref().unwrap();
    assert_eq!(usage.prompt_tokens, 20);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage.total_tokens, 27);
}

/// Test response conversion with tool calls
///
/// Verifies that tool calls are properly converted between OpenAI and
/// Anthropic formats, preserving tool IDs, names, and arguments.
#[test]
fn unit_response_tool_calls_conversion() {
    // Create Anthropic response with tool use
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_tool789".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![
            anthropic::ContentBlock::Text {
                text: "I'll check the weather for you.".to_string(),
            },
            anthropic::ContentBlock::ToolUse {
                id: "toolu_weather123".to_string(),
                name: "get_weather".to_string(),
                input: json!({
                    "location": "Boston, MA",
                    "units": "fahrenheit"
                }),
            },
        ],
        stop_reason: Some(anthropic::StopReason::ToolUse),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 30,
            output_tokens: 25,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let openai_response = conversion.payload;

    // Verify tool call conversion
    assert!(openai_response.choices[0].message.tool_calls.is_some());
    let tool_calls = openai_response.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "toolu_weather123");
    assert_eq!(tool_calls[0].function.name, "get_weather");

    // Verify arguments are valid JSON
    let args: serde_json::Value = serde_json::from_str(&tool_calls[0].function.arguments)
        .expect("Tool call arguments should be valid JSON");
    assert_eq!(args["location"], "Boston, MA");
    assert_eq!(args["units"], "fahrenheit");

    // Verify finish reason
    assert!(matches!(
        openai_response.choices[0].finish_reason,
        Some(openai::FinishReason::ToolCalls)
    ));

    // Verify text content is preserved
    assert!(openai_response.choices[0].message.content.is_some());
    assert!(
        openai_response.choices[0]
            .message
            .content
            .as_ref()
            .unwrap()
            .contains("check the weather")
    );
}

/// Test response with multiple tool calls
///
/// Verifies that responses with multiple tool calls are handled correctly.
#[test]
fn unit_response_multiple_tool_calls() {
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_multi_tools".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![
            anthropic::ContentBlock::ToolUse {
                id: "toolu_1".to_string(),
                name: "get_weather".to_string(),
                input: json!({"location": "Boston"}),
            },
            anthropic::ContentBlock::ToolUse {
                id: "toolu_2".to_string(),
                name: "get_time".to_string(),
                input: json!({"timezone": "EST"}),
            },
        ],
        stop_reason: Some(anthropic::StopReason::ToolUse),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 40,
            output_tokens: 30,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let openai_response = conversion.payload;

    // Verify multiple tool calls
    assert!(openai_response.choices[0].message.tool_calls.is_some());
    let tool_calls = openai_response.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 2);

    assert_eq!(tool_calls[0].id, "toolu_1");
    assert_eq!(tool_calls[0].function.name, "get_weather");

    assert_eq!(tool_calls[1].id, "toolu_2");
    assert_eq!(tool_calls[1].function.name, "get_time");
}

/// Test response with thinking blocks (Anthropic-specific)
///
/// Verifies that Anthropic thinking blocks are handled appropriately
/// when converting to OpenAI format (they should be dropped).
#[test]
fn unit_response_thinking_blocks() {
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_thinking".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![
            anthropic::ContentBlock::Thinking {
                thinking: "Let me think about this...".to_string(),
                signature: String::new(),
            },
            anthropic::ContentBlock::Text {
                text: "The answer is 42.".to_string(),
            },
        ],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 15,
            output_tokens: 20,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let openai_response = conversion.payload;

    // Verify thinking blocks are dropped and only text remains
    assert!(openai_response.choices[0].message.content.is_some());
    let content = openai_response.choices[0].message.content.as_ref().unwrap();

    // Should only contain the text block, not the thinking
    assert!(!content.contains("Let me think"));
    assert!(content.contains("The answer is 42"));
}

/// Test response at token limit (max_tokens stop reason)
///
/// Verifies that the max_tokens stop reason is properly handled and converted.
#[test]
fn unit_response_max_tokens() {
    // Anthropic response at token limit
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_maxtoken".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![anthropic::ContentBlock::Text {
            text: "This response was cut off due to".to_string(),
        }],
        stop_reason: Some(anthropic::StopReason::MaxTokens),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 10,
            output_tokens: 100, // Hit the limit
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let conversion = result.unwrap();
    let openai_response = conversion.payload;

    // Verify stop reason is mapped to length
    assert_eq!(
        openai_response.choices[0].finish_reason,
        Some(openai::FinishReason::Length)
    );

    // Test reverse conversion (OpenAI to Anthropic)
    let result_reverse = anthropic_to_openai::convert_response_to_anthropic(openai_response);
    assert!(result_reverse.is_ok(), "Reverse conversion should succeed");

    let anthropic_response_converted = result_reverse.unwrap().payload;
    assert!(matches!(
        anthropic_response_converted.stop_reason,
        Some(anthropic::StopReason::MaxTokens)
    ));
}

/// Test response with usage statistics
///
/// Verifies that usage statistics (token counts) are properly converted
/// between formats with correct total calculation.
#[test]
fn unit_response_usage_statistics() {
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_usage".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![anthropic::ContentBlock::Text {
            text: "Test response.".to_string(),
        }],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 123,
            output_tokens: 456,
        },
    };

    // Convert to OpenAI format
    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok(), "Conversion should succeed");

    let openai_response = result.unwrap().payload;

    // Verify usage conversion
    assert!(openai_response.usage.is_some());
    let usage = openai_response.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 123);
    assert_eq!(usage.completion_tokens, 456);
    assert_eq!(usage.total_tokens, 579); // Should be sum of input and output

    // Test reverse conversion
    let openai_to_anthropic = openai::CreateChatCompletionResponse {
        id: "chatcmpl-usage2".to_string(),
        object: "chat.completion".to_string(),
        created: 1234567890,
        model: "gpt-4o".to_string(),
        choices: vec![openai::ChatChoice {
            index: 0,
            #[allow(deprecated)]
            message: openai::ChatCompletionResponseMessage {
                role: openai::Role::Assistant,
                content: Some("Test".to_string()),
                refusal: None,
                tool_calls: None,
                function_call: None,
                audio: None,
            },
            finish_reason: Some(openai::FinishReason::Stop),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 789,
            completion_tokens: 321,
            total_tokens: 1110,
            ..Default::default()
        }),
        system_fingerprint: None,
        service_tier: None,
    };

    let result_reverse = anthropic_to_openai::convert_response_to_anthropic(openai_to_anthropic);
    assert!(result_reverse.is_ok());

    let anthropic_converted = result_reverse.unwrap().payload;
    assert_eq!(anthropic_converted.usage.input_tokens, 789);
    assert_eq!(anthropic_converted.usage.output_tokens, 321);
}

/// Test response ID format preservation and conversion
///
/// Verifies that response IDs are properly formatted according to each
/// API's conventions (chatcmpl- for OpenAI, msg_ for Anthropic).
#[test]
fn unit_response_id_formats() {
    // Test Anthropic to OpenAI ID conversion
    let anthropic_response = anthropic::CreateMessageResponse {
        id: "msg_abc123xyz".to_string(),
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        model: "claude-3.5-sonnet-20241022".to_string(),
        content: vec![anthropic::ContentBlock::Text {
            text: "Test".to_string(),
        }],
        stop_reason: Some(anthropic::StopReason::EndTurn),
        stop_sequence: None,
        usage: anthropic::Usage {
            input_tokens: 10,
            output_tokens: 5,
        },
    };

    let result = anthropic_to_openai::convert_response(anthropic_response);
    assert!(result.is_ok());

    let openai_response = result.unwrap().payload;

    // OpenAI response should have chatcmpl- prefix
    assert!(openai_response.id.starts_with("chatcmpl-"));
    // Should contain the original Anthropic ID
    assert!(openai_response.id.contains("msg_abc123xyz"));

    // Test OpenAI to Anthropic - ID is preserved as-is
    let openai_input = openai::CreateChatCompletionResponse {
        id: "chatcmpl-test456".to_string(),
        object: "chat.completion".to_string(),
        created: 1234567890,
        model: "gpt-4o".to_string(),
        choices: vec![openai::ChatChoice {
            index: 0,
            #[allow(deprecated)]
            message: openai::ChatCompletionResponseMessage {
                role: openai::Role::Assistant,
                content: Some("Test".to_string()),
                refusal: None,
                tool_calls: None,
                function_call: None,
                audio: None,
            },
            finish_reason: Some(openai::FinishReason::Stop),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            ..Default::default()
        }),
        system_fingerprint: None,
        service_tier: None,
    };

    let result_reverse = anthropic_to_openai::convert_response_to_anthropic(openai_input);
    assert!(result_reverse.is_ok());

    let anthropic_converted = result_reverse.unwrap().payload;
    // ID is preserved from OpenAI format
    assert_eq!(anthropic_converted.id, "chatcmpl-test456");
}
