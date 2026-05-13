// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for OpenAI Responses API translation pairs
//!
//! Tests the 4 new translation pairs:
//! 1. Chat → Responses
//! 2. Responses → Chat
//! 3. Anthropic → Responses
//! 4. Responses → Anthropic

use crate::converters::*;
use crate::openai_responses_types::*;
use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use serde_json::json;

// ============================================================================
// Chat ↔ Responses Tests
// ============================================================================

/// Verifies Chat API request with system message converts to Responses format.
#[test]
fn test_chat_to_responses_simple_text() {
    // Create a simple chat request
    #[allow(deprecated)]
    let chat_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::System(
                openai::ChatCompletionRequestSystemMessage {
                    content: openai::ChatCompletionRequestSystemMessageContent::Text(
                        "You are helpful.".to_string(),
                    ),
                    name: None,
                },
            ),
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text("Hello".to_string()),
                name: None,
            }),
        ],
        temperature: Some(0.7),
        max_completion_tokens: Some(100),
        stream: Some(false),
        ..Default::default()
    };

    // Convert to Responses format
    let result = chat_to_responses_request(chat_request).unwrap();
    let responses_req = result.payload;

    // Verify conversion
    assert_eq!(responses_req.model, "gpt-4o");
    assert_eq!(
        responses_req.instructions,
        Some("You are helpful.".to_string())
    );
    assert_eq!(responses_req.input.len(), 1);
    assert_eq!(responses_req.temperature, Some(0.7));
    assert_eq!(responses_req.max_output_tokens, Some(100));

    // Verify the user message was converted
    match &responses_req.input[0] {
        ResponsesInputItem::Message { role, content, .. } => {
            assert_eq!(*role, ResponsesRole::User);
            assert_eq!(content.len(), 1);
            match &content[0] {
                ResponsesContent::InputText { text } => {
                    assert_eq!(text, "Hello");
                }
                _ => panic!("Expected InputText"),
            }
        }
        _ => panic!("Expected Message item"),
    }
}

/// Verifies Chat API tool definitions convert to Responses function tools.
#[test]
fn test_chat_to_responses_with_tools() {
    // Create chat request with tools
    #[allow(deprecated)]
    let chat_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![openai::ChatCompletionRequestMessage::User(
            openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text(
                    "What's the weather?".to_string(),
                ),
                name: None,
            },
        )],
        tools: Some(vec![openai::ChatCompletionTool {
            r#type: openai::ChatCompletionToolType::Function,
            function: openai::FunctionObject {
                name: "get_weather".to_string(),
                description: Some("Get weather".to_string()),
                parameters: Some(json!({
                    "type": "object",
                    "properties": {
                        "location": {"type": "string"}
                    }
                })),
                strict: None,
            },
        }]),
        ..Default::default()
    };

    let result = chat_to_responses_request(chat_request).unwrap();
    let responses_req = result.payload;

    // Verify tools were converted
    assert!(responses_req.tools.is_some());
    let tools = responses_req.tools.unwrap();
    assert_eq!(tools.len(), 1);
    match &tools[0] {
        ResponsesTool::Function {
            name,
            description,
            parameters,
            ..
        } => {
            assert_eq!(name, "get_weather");
            assert_eq!(description, &Some("Get weather".to_string()));
            assert!(parameters.is_object());
        }
        ResponsesTool::Unsupported => panic!("expected converted function tool"),
    }
}

/// Verifies Responses API response converts to Chat API completion format.
#[test]
fn test_responses_to_chat_simple_response() {
    // Create a Responses response
    let responses_response = ResponsesResponse {
        id: "resp-123".to_string(),
        status: ResponsesStatus::Completed,
        output: vec![ResponsesOutputItem::Message {
            role: ResponsesRole::Assistant,
            content: vec![ResponsesContent::OutputText {
                text: "Hello there!".to_string(),
            }],
            id: None,
        }],
        usage: Some(ResponsesUsage {
            input_tokens: 10,
            output_tokens: 5,
        }),
        model: Some("gpt-4o".to_string()),
    };

    // Convert to Chat format
    let result = responses_to_chat_response(responses_response).unwrap();
    let chat_response = result.payload;

    // Verify conversion
    assert_eq!(chat_response.model, "gpt-4o");
    assert_eq!(chat_response.choices.len(), 1);
    let choice = &chat_response.choices[0];
    assert_eq!(choice.message.content, Some("Hello there!".to_string()));
    assert_eq!(choice.finish_reason, Some(openai::FinishReason::Stop));

    // Verify usage
    let usage = chat_response.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 5);
}

/// Verifies Responses function calls convert to Chat tool_calls format.
#[test]
fn test_responses_to_chat_with_function_call() {
    // Create a Responses response with function call
    let responses_response = ResponsesResponse {
        id: "resp-456".to_string(),
        status: ResponsesStatus::Completed,
        output: vec![
            ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: "Let me check the weather.".to_string(),
                }],
                id: None,
            },
            ResponsesOutputItem::FunctionCall {
                call_id: "call_abc".to_string(),
                name: "get_weather".to_string(),
                arguments: r#"{"location":"NYC"}"#.to_string(),
                id: None,
            },
        ],
        usage: Some(ResponsesUsage {
            input_tokens: 20,
            output_tokens: 15,
        }),
        model: Some("gpt-4o".to_string()),
    };

    let result = responses_to_chat_response(responses_response).unwrap();
    let chat_response = result.payload;

    // Verify message has tool calls
    let choice = &chat_response.choices[0];
    assert_eq!(
        choice.message.content,
        Some("Let me check the weather.".to_string())
    );
    assert!(choice.message.tool_calls.is_some());

    let tool_calls = choice.message.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "call_abc");
    assert_eq!(tool_calls[0].function.name, "get_weather");
}

/// Tests Chat to Responses to Chat roundtrip preserves key fields.
#[test]
fn test_chat_responses_round_trip() {
    // Test that converting Chat → Responses → Chat preserves information
    #[allow(deprecated)]
    let original_chat = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![
            openai::ChatCompletionRequestMessage::System(
                openai::ChatCompletionRequestSystemMessage {
                    content: openai::ChatCompletionRequestSystemMessageContent::Text(
                        "Be concise.".to_string(),
                    ),
                    name: None,
                },
            ),
            openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
                content: openai::ChatCompletionRequestUserMessageContent::Text("Hi".to_string()),
                name: None,
            }),
        ],
        temperature: Some(0.5),
        ..Default::default()
    };

    // Convert Chat → Responses
    let responses_req = chat_to_responses_request(original_chat.clone()).unwrap().payload;

    // Convert Responses → Chat
    let chat_req = responses_to_chat_request(responses_req).unwrap().payload;

    // Verify key fields are preserved
    assert_eq!(chat_req.model, original_chat.model);
    assert_eq!(chat_req.temperature, original_chat.temperature);
    // Messages should be preserved (system + user)
    assert_eq!(chat_req.messages.len(), 2);
}

// ============================================================================
// Anthropic ↔ Responses Tests
// ============================================================================

/// Verifies Anthropic Messages request converts to Responses input format.
#[test]
fn test_anthropic_to_responses_simple_message() {
    // Create Anthropic request
    let anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
        model: "claude-3-5-sonnet-20241022".to_string(),
        messages: vec![anthropic::Message::new_blocks(
            anthropic::Role::User,
            vec![anthropic::ContentBlock::text("Hello Claude".to_string())],
        )],
        max_tokens: 100,
    });

    // Convert to Responses
    let result = anthropic_to_responses_request(anthropic_req).unwrap();
    let responses_req = result.payload;

    // Verify conversion
    assert_eq!(responses_req.model, "claude-3-5-sonnet-20241022");
    assert_eq!(responses_req.max_output_tokens, Some(100));
    assert_eq!(responses_req.input.len(), 1);

    // Verify message content
    match &responses_req.input[0] {
        ResponsesInputItem::Message { role, content, .. } => {
            assert_eq!(*role, ResponsesRole::User);
            assert_eq!(content.len(), 1);
            match &content[0] {
                ResponsesContent::InputText { text } => {
                    assert_eq!(text, "Hello Claude");
                }
                _ => panic!("Expected InputText"),
            }
        }
        _ => panic!("Expected Message item"),
    }
}

/// Verifies Anthropic system prompt converts to Responses instructions field.
#[test]
fn test_anthropic_to_responses_with_system() {
    // Create Anthropic request with system prompt
    let mut anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
        model: "claude-3-5-sonnet-20241022".to_string(),
        messages: vec![anthropic::Message::new_blocks(
            anthropic::Role::User,
            vec![anthropic::ContentBlock::text("Test".to_string())],
        )],
        max_tokens: 100,
    });
    anthropic_req.system = Some("You are a test assistant.".to_string());

    // Convert to Responses
    let result = anthropic_to_responses_request(anthropic_req).unwrap();
    let responses_req = result.payload;

    // Verify system message became instructions
    assert_eq!(
        responses_req.instructions,
        Some("You are a test assistant.".to_string())
    );
}

/// Verifies Anthropic tool definitions convert to Responses function tools.
#[test]
fn test_anthropic_to_responses_with_tools() {
    // Create Anthropic request with tools
    let mut anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
        model: "claude-3-5-sonnet-20241022".to_string(),
        messages: vec![anthropic::Message::new_blocks(
            anthropic::Role::User,
            vec![anthropic::ContentBlock::text("Use tools".to_string())],
        )],
        max_tokens: 100,
    });
    anthropic_req.tools = Some(vec![anthropic::Tool {
        name: "calculator".to_string(),
        description: Some("Calculate things".to_string()),
        input_schema: json!({
            "type": "object",
            "properties": {
                "expression": {"type": "string"}
            }
        }),
    }]);

    // Convert to Responses
    let result = anthropic_to_responses_request(anthropic_req).unwrap();
    let responses_req = result.payload;

    // Verify tools were converted
    assert!(responses_req.tools.is_some());
    let tools = responses_req.tools.unwrap();
    assert_eq!(tools.len(), 1);
    match &tools[0] {
        ResponsesTool::Function {
            name, description, ..
        } => {
            assert_eq!(name, "calculator");
            assert_eq!(description, &Some("Calculate things".to_string()));
        }
        ResponsesTool::Unsupported => panic!("expected converted function tool"),
    }
}

/// Verifies Anthropic tool_use and tool_result convert to Responses function calls.
#[test]
fn test_anthropic_to_responses_with_tool_use() {
    // Create Anthropic request with tool use in assistant message
    let anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
        model: "claude-3-5-sonnet-20241022".to_string(),
        messages: vec![
            anthropic::Message::new_blocks(
                anthropic::Role::User,
                vec![anthropic::ContentBlock::text("Calculate 2+2".to_string())],
            ),
            anthropic::Message::new_blocks(
                anthropic::Role::Assistant,
                vec![anthropic::ContentBlock::ToolUse {
                    id: "toolu_123".to_string(),
                    name: "calculator".to_string(),
                    input: json!({"expression": "2+2"}),
                }],
            ),
            anthropic::Message::new_blocks(
                anthropic::Role::User,
                vec![anthropic::ContentBlock::ToolResult {
                    tool_use_id: "toolu_123".to_string(),
                    content: "4".to_string(),
                }],
            ),
        ],
        max_tokens: 100,
    });

    // Convert to Responses
    let result = anthropic_to_responses_request(anthropic_req).unwrap();
    let responses_req = result.payload;

    // Verify 3 messages were converted to 3 input items
    assert_eq!(responses_req.input.len(), 3); // user message, function call, function call output

    // Check that tool use was converted to FunctionCall
    let has_function_call = responses_req
        .input
        .iter()
        .any(|item| matches!(item, ResponsesInputItem::FunctionCall { .. }));
    assert!(has_function_call);

    // Check that tool result was converted to FunctionCallOutput
    let has_function_output = responses_req
        .input
        .iter()
        .any(|item| matches!(item, ResponsesInputItem::FunctionCallOutput { .. }));
    assert!(has_function_output);
}

/// Verifies Responses output converts to Anthropic Messages response format.
#[test]
fn test_responses_to_anthropic_simple_response() {
    // Create Responses response
    let responses_response = ResponsesResponse {
        id: "resp-789".to_string(),
        status: ResponsesStatus::Completed,
        output: vec![ResponsesOutputItem::Message {
            role: ResponsesRole::Assistant,
            content: vec![ResponsesContent::OutputText {
                text: "I can help!".to_string(),
            }],
            id: None,
        }],
        usage: Some(ResponsesUsage {
            input_tokens: 15,
            output_tokens: 8,
        }),
        model: Some("gpt-4o".to_string()),
    };

    // Convert to Anthropic
    let result = responses_to_anthropic_response(responses_response).unwrap();
    let anthropic_response = result.payload;

    // Verify conversion
    assert_eq!(anthropic_response.id, "resp-789");
    assert_eq!(anthropic_response.model, "gpt-4o");
    assert_eq!(anthropic_response.content.len(), 1);

    match &anthropic_response.content[0] {
        anthropic::ContentBlock::Text { text } => {
            assert_eq!(text, "I can help!");
        }
        _ => panic!("Expected Text block"),
    }

    // Verify usage
    assert_eq!(anthropic_response.usage.input_tokens, 15);
    assert_eq!(anthropic_response.usage.output_tokens, 8);
}

/// Verifies Responses function calls convert to Anthropic tool_use blocks.
#[test]
fn test_responses_to_anthropic_with_function_call() {
    // Create Responses response with function call
    let responses_response = ResponsesResponse {
        id: "resp-abc".to_string(),
        status: ResponsesStatus::Completed,
        output: vec![
            ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: "Let me search for that.".to_string(),
                }],
                id: None,
            },
            ResponsesOutputItem::FunctionCall {
                call_id: "call_xyz".to_string(),
                name: "web_search".to_string(),
                arguments: r#"{"query":"test"}"#.to_string(),
                id: None,
            },
        ],
        usage: Some(ResponsesUsage {
            input_tokens: 25,
            output_tokens: 20,
        }),
        model: Some("gpt-4o".to_string()),
    };

    // Convert to Anthropic
    let result = responses_to_anthropic_response(responses_response).unwrap();
    let anthropic_response = result.payload;

    // Verify content has both text and tool use
    assert_eq!(anthropic_response.content.len(), 2);

    match &anthropic_response.content[0] {
        anthropic::ContentBlock::Text { text } => {
            assert_eq!(text, "Let me search for that.");
        }
        _ => panic!("Expected Text block"),
    }

    match &anthropic_response.content[1] {
        anthropic::ContentBlock::ToolUse { id, name, input } => {
            assert_eq!(id, "call_xyz");
            assert_eq!(name, "web_search");
            assert_eq!(input["query"], "test");
        }
        _ => panic!("Expected ToolUse block"),
    }

    // Verify stop reason is ToolUse when function calls are present
    assert!(matches!(
        anthropic_response.stop_reason,
        Some(anthropic::StopReason::ToolUse)
    ));
}

/// Verifies Responses reasoning blocks convert to Anthropic thinking blocks.
#[test]
fn test_responses_to_anthropic_with_reasoning() {
    // Create Responses response with reasoning
    let responses_response = ResponsesResponse {
        id: "resp-thinking".to_string(),
        status: ResponsesStatus::Completed,
        output: vec![
            ResponsesOutputItem::Reasoning {
                id: "reason_1".to_string(),
                encrypted_content: Some("encrypted_data".to_string()),
                summary: vec![ReasoningSummary {
                    type_: "summary_text".to_string(),
                    text: "Let me think about this...".to_string(),
                }],
            },
            ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: "Here's my answer.".to_string(),
                }],
                id: None,
            },
        ],
        usage: Some(ResponsesUsage {
            input_tokens: 30,
            output_tokens: 25,
        }),
        model: Some("gpt-4o".to_string()),
    };

    // Convert to Anthropic
    let result = responses_to_anthropic_response(responses_response).unwrap();
    let anthropic_response = result.payload;

    // Verify reasoning was converted to thinking block
    assert_eq!(anthropic_response.content.len(), 2);

    match &anthropic_response.content[0] {
        anthropic::ContentBlock::Thinking {
            thinking,
            signature: _,
        } => {
            assert_eq!(thinking, "Let me think about this...");
        }
        _ => panic!("Expected Thinking block"),
    }

    // Should have warning about encrypted content being lost
    assert!(!result.warnings.is_empty());
}

// ============================================================================
// Streaming Translation Tests
// ============================================================================

/// Verifies Chat streaming chunks convert to Responses delta events.
#[test]
fn test_chat_to_responses_streaming() {
    // Create a chat stream chunk
    #[allow(deprecated)]
    let chat_chunk = openai::CreateChatCompletionStreamResponse {
        id: "chatcmpl-123".to_string(),
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: openai::ChatCompletionStreamResponseDelta {
                content: Some("Hello ".to_string()),
                function_call: None,
                tool_calls: None,
                role: Some(openai::Role::Assistant),
                refusal: None,
            },
            finish_reason: None,
            logprobs: None,
        }],
        created: 1234567890,
        model: "gpt-4o".to_string(),
        service_tier: None,
        system_fingerprint: None,
        object: "chat.completion.chunk".to_string(),
        usage: None,
    };

    // Convert to Responses streaming
    let result = streaming::chat_to_responses_chunk(chat_chunk).unwrap();
    assert!(result.is_some());

    let responses_chunk = result.unwrap().payload;
    assert_eq!(responses_chunk.type_, "response.output_item.delta");
    assert!(responses_chunk.delta.is_some());

    match responses_chunk.delta.unwrap() {
        ResponsesStreamDelta::OutputText { text } => {
            assert_eq!(text, "Hello ");
        }
        _ => panic!("Expected OutputText delta"),
    }
}

/// Verifies Responses streaming deltas convert to Chat stream chunks.
#[test]
fn test_responses_to_chat_streaming() {
    // Create a Responses stream chunk
    let responses_chunk = ResponsesStreamChunk {
        type_: "response.output_item.delta".to_string(),
        delta: Some(ResponsesStreamDelta::OutputText {
            text: "World!".to_string(),
        }),
        index: Some(0),
        response_id: Some("resp-456".to_string()),
        status: None,
        usage: None,
    };

    // Convert to Chat streaming
    let result = streaming::responses_to_chat_chunk(responses_chunk).unwrap();
    assert!(result.is_some());

    let chat_chunk = result.unwrap().payload;
    assert_eq!(chat_chunk.choices.len(), 1);
    assert_eq!(
        chat_chunk.choices[0].delta.content,
        Some("World!".to_string())
    );
}

/// Verifies Anthropic streaming events convert to Responses delta format.
#[test]
fn test_anthropic_to_responses_streaming() {
    // Create Anthropic stream event
    let anthropic_event = anthropic::StreamEvent::ContentBlockDelta {
        index: 0,
        delta: anthropic::ContentBlockDelta::TextDelta {
            text: "Streaming text".to_string(),
        },
    };

    // Convert to Responses streaming
    let result = streaming::anthropic_to_responses_chunk(anthropic_event).unwrap();
    assert!(result.is_some());

    let responses_chunk = result.unwrap().payload;
    assert_eq!(responses_chunk.type_, "response.output_item.delta");
    match responses_chunk.delta.unwrap() {
        ResponsesStreamDelta::OutputText { text } => {
            assert_eq!(text, "Streaming text");
        }
        _ => panic!("Expected OutputText delta"),
    }
}

/// Verifies Responses streaming deltas convert to Anthropic content_block events.
#[test]
fn test_responses_to_anthropic_streaming() {
    // Create Responses stream chunk
    let responses_chunk = ResponsesStreamChunk {
        type_: "response.output_item.delta".to_string(),
        delta: Some(ResponsesStreamDelta::OutputText {
            text: "Claude response".to_string(),
        }),
        index: Some(0),
        response_id: None,
        status: None,
        usage: None,
    };

    // Convert to Anthropic streaming
    let result = streaming::responses_to_anthropic_chunk(responses_chunk).unwrap();
    assert!(result.is_some());

    let anthropic_event = result.unwrap().payload;
    match anthropic_event {
        anthropic::StreamEvent::ContentBlockDelta { delta, .. } => match delta {
            anthropic::ContentBlockDelta::TextDelta { text } => {
                assert_eq!(text, "Claude response");
            }
            _ => panic!("Expected TextDelta"),
        },
        _ => panic!("Expected ContentBlockDelta event"),
    }
}

// ============================================================================
// Edge Cases and Error Handling
// ============================================================================

/// Verifies empty messages array returns an error during conversion.
#[test]
fn test_empty_messages_error() {
    // Test that empty messages return an error
    #[allow(deprecated)]
    let chat_request = openai::CreateChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: vec![],
        ..Default::default()
    };

    let result = chat_to_responses_request(chat_request);
    assert!(result.is_err());
}

/// Tests ResponsesStatus maps correctly to OpenAI finish_reason values.
#[test]
fn test_status_to_finish_reason_mapping() {
    // Test all status mappings
    let statuses = vec![
        (ResponsesStatus::Completed, openai::FinishReason::Stop),
        (ResponsesStatus::Incomplete, openai::FinishReason::Length),
        (ResponsesStatus::Failed, openai::FinishReason::ContentFilter),
        (ResponsesStatus::Cancelled, openai::FinishReason::Stop),
    ];

    for (status, expected_finish) in statuses {
        let response = ResponsesResponse {
            id: "test".to_string(),
            status,
            output: vec![ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: "Test".to_string(),
                }],
                id: None,
            }],
            usage: None,
            model: None,
        };

        let result = responses_to_chat_response(response).unwrap();
        assert_eq!(
            result.payload.choices[0].finish_reason,
            Some(expected_finish)
        );
    }
}

/// Tests Anthropic stop_reason maps correctly to Responses status values.
#[test]
fn test_stop_reason_mapping() {
    // Test Anthropic stop reason mappings
    let reasons = vec![
        (anthropic::StopReason::EndTurn, ResponsesStatus::Completed),
        (
            anthropic::StopReason::MaxTokens,
            ResponsesStatus::Incomplete,
        ),
        (anthropic::StopReason::ToolUse, ResponsesStatus::Completed),
        (anthropic::StopReason::Refusal, ResponsesStatus::Failed),
        (
            anthropic::StopReason::StopSequence,
            ResponsesStatus::Completed,
        ),
    ];

    for (stop_reason, expected_status) in reasons {
        let anthropic_response = anthropic::CreateMessageResponse {
            id: "msg_test".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            content: vec![anthropic::ContentBlock::text("Test".to_string())],
            model: "claude-3-5-sonnet-20241022".to_string(),
            stop_reason: Some(stop_reason),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 10,
                output_tokens: 5,
            },
        };

        let result = anthropic_to_responses_response(anthropic_response).unwrap();
        assert_eq!(result.payload.status, expected_status);
    }
}
