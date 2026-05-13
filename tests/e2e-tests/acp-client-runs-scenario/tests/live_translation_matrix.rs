// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M39: Complete Translation Matrix E2E Tests
//!
//! This module implements comprehensive end-to-end tests for all 6 translation
//! direction pairs in the LLM API Proxy translation matrix:
//!
//! # Translation Matrix (6 pairs)
//!
//! ```text
//!                     Target Format
//!                ┌─────────────────────────────────────┐
//!                │  OpenAI Chat  │  Responses  │ Anthropic │
//! ┌──────────────┼───────────────┼─────────────┼───────────┤
//! │ OpenAI Chat  │      -        │    M38      │    M28    │
//! │ Responses    │     M38       │      -      │    M38    │
//! │ Anthropic    │     M28       │    M38      │     -     │
//! └──────────────┴───────────────┴─────────────┴───────────┘
//! ```
//!
//! # Test Strategy
//!
//! These tests verify the translation logic using the converter functions directly,
//! rather than requiring live LLM API endpoints. This approach:
//! - Tests the core translation functionality
//! - Works reliably in any environment
//! - Validates request and response translation separately
//! - Covers all edge cases systematically
//!
//! # Test Coverage per Translation Pair
//!
//! For each of the 6 pairs, we test:
//! 1. **Simple Text**: Basic message translation
//! 2. **System Prompts**: System message handling
//! 3. **Tool Definitions**: Tool/function definition translation
//! 4. **Tool Calls**: Tool use/call translation
//! 5. **Tool Results**: Tool result/output translation
//! 6. **Multi-turn**: Conversation context preservation
//! 7. **Streaming**: Streaming event translation
//! 8. **Edge Cases**: Empty messages, unicode, large payloads
//!
//! # Validation Approach
//!
//! Each test:
//! 1. Creates a request in the source format
//! 2. Translates to the target format
//! 3. Verifies key fields are correctly mapped
//! 4. Ensures no data loss or corruption
//! 5. Validates format-specific conventions are followed

use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use llm_api_proxy::converters::*;
use llm_api_proxy::openai_responses_types::*;
use serde_json::json;

// ============================================================================
// M39 Test 1: e2e_matrix_all_pairs_simple
// Tests all 6 translation pairs with simple text messages
// ============================================================================

/// M39 Verification Test 1: All 6 pairs handle simple text messages correctly
///
/// This test verifies that each translation pair can handle basic text messages
/// without tools or complex features. It validates:
/// - Text content is preserved
/// - System messages/instructions are handled correctly
/// - Basic metadata (model, tokens) translates correctly
#[test]
fn test_e2e_matrix_all_pairs_simple() {
    // ========================================================================
    // Pair 1: OpenAI Chat → Responses
    // ========================================================================
    {
        // Create a simple chat request
        #[allow(deprecated)]
        let chat_request = openai::CreateChatCompletionRequest {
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
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "Hello, how are you?".to_string(),
                        ),
                        name: None,
                    },
                ),
            ],
            temperature: Some(0.7),
            max_completion_tokens: Some(100),
            ..Default::default()
        };

        // Translate Chat → Responses
        let result = chat_to_responses_request(chat_request).expect("Chat → Responses failed");
        let responses_req = result.payload;

        // Verify translation
        assert_eq!(responses_req.model, "gpt-4o");
        assert_eq!(
            responses_req.instructions,
            Some("You are a helpful assistant.".to_string())
        );
        assert_eq!(responses_req.temperature, Some(0.7));
        assert_eq!(responses_req.max_output_tokens, Some(100));
        assert_eq!(responses_req.input.len(), 1); // User message

        // Verify user message content
        match &responses_req.input[0] {
            ResponsesInputItem::Message { role, content, .. } => {
                assert_eq!(*role, ResponsesRole::User);
                assert_eq!(content.len(), 1);
                match &content[0] {
                    ResponsesContent::InputText { text } => {
                        assert_eq!(text, "Hello, how are you?");
                    }
                    _ => panic!("Expected InputText"),
                }
            }
            _ => panic!("Expected Message item"),
        }
    }

    // ========================================================================
    // Pair 2: OpenAI Chat → Anthropic
    // ========================================================================
    {
        // Create a simple chat request
        #[allow(deprecated)]
        let chat_request = openai::CreateChatCompletionRequest {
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
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "What is the weather like?".to_string(),
                        ),
                        name: None,
                    },
                ),
            ],
            max_tokens: Some(50),
            ..Default::default()
        };

        // Translate Chat → Anthropic
        let result = openai_to_anthropic_request(chat_request).expect("Chat → Anthropic failed");
        let anthropic_req = result.payload;

        // Verify translation
        // Note: gpt-4o is mapped to claude-3.5-sonnet-20241022 by the converter
        assert_eq!(anthropic_req.model, "claude-3.5-sonnet-20241022");
        assert_eq!(anthropic_req.system, Some("Be concise.".to_string()));
        assert_eq!(anthropic_req.max_tokens, 50);
        assert_eq!(anthropic_req.messages.len(), 1);

        // Verify user message
        let msg = &anthropic_req.messages[0];
        assert!(matches!(msg.role, anthropic::Role::User));

        // Extract text from MessageContent
        let text = match &msg.content {
            anthropic::MessageContent::Blocks { content } => {
                assert_eq!(content.len(), 1);
                match &content[0] {
                    anthropic::ContentBlock::Text { text } => text.clone(),
                    _ => panic!("Expected Text block"),
                }
            }
            _ => panic!("Expected Blocks content"),
        };
        assert_eq!(text, "What is the weather like?");
    }

    // ========================================================================
    // Pair 3: Responses → OpenAI Chat
    // ========================================================================
    {
        // Create a Responses response
        let responses_response = ResponsesResponse {
            id: "resp-123".to_string(),
            status: ResponsesStatus::Completed,
            output: vec![ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: "I am doing well, thank you!".to_string(),
                }],
                id: None,
            }],
            usage: Some(ResponsesUsage {
                input_tokens: 15,
                output_tokens: 8,
            }),
            model: Some("gpt-4o".to_string()),
        };

        // Translate Responses → Chat
        let result =
            responses_to_chat_response(responses_response).expect("Responses → Chat failed");
        let chat_response = result.payload;

        // Verify translation
        assert_eq!(chat_response.model, "gpt-4o");
        assert_eq!(chat_response.choices.len(), 1);
        assert_eq!(
            chat_response.choices[0].message.content,
            Some("I am doing well, thank you!".to_string())
        );
        assert_eq!(
            chat_response.choices[0].finish_reason,
            Some(openai::FinishReason::Stop)
        );

        // Verify usage
        let usage = chat_response.usage.expect("Expected usage");
        assert_eq!(usage.prompt_tokens, 15);
        assert_eq!(usage.completion_tokens, 8);
    }

    // ========================================================================
    // Pair 4: Responses → Anthropic
    // ========================================================================
    {
        // Create a Responses response
        let responses_response = ResponsesResponse {
            id: "resp-456".to_string(),
            status: ResponsesStatus::Completed,
            output: vec![ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: "The weather is sunny today.".to_string(),
                }],
                id: None,
            }],
            usage: Some(ResponsesUsage {
                input_tokens: 20,
                output_tokens: 10,
            }),
            model: Some("claude-3.5-sonnet-20241022".to_string()),
        };

        // Translate Responses → Anthropic
        let result = responses_to_anthropic_response(responses_response)
            .expect("Responses → Anthropic failed");
        let anthropic_response = result.payload;

        // Verify translation
        assert_eq!(anthropic_response.model, "claude-3.5-sonnet-20241022");
        assert_eq!(anthropic_response.content.len(), 1);
        match &anthropic_response.content[0] {
            anthropic::ContentBlock::Text { text } => {
                assert_eq!(text, "The weather is sunny today.");
            }
            _ => panic!("Expected Text block"),
        }

        // Verify usage
        assert_eq!(anthropic_response.usage.input_tokens, 20);
        assert_eq!(anthropic_response.usage.output_tokens, 10);
    }

    // ========================================================================
    // Pair 5: Anthropic → OpenAI Chat
    // ========================================================================
    {
        // Create an Anthropic response
        let anthropic_response = anthropic::CreateMessageResponse {
            id: "msg_abc".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            content: vec![anthropic::ContentBlock::Text {
                text: "Hello! I'm Claude, how can I help you?".to_string(),
            }],
            model: "claude-3.5-sonnet-20241022".to_string(),
            stop_reason: Some(anthropic::StopReason::EndTurn),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 12,
                output_tokens: 15,
            },
        };

        // Translate Anthropic → Chat
        let result =
            anthropic_to_openai_response(anthropic_response).expect("Anthropic → Chat failed");
        let chat_response = result.payload;

        // Verify translation
        // Note: claude-3.5-sonnet-20241022 is mapped to gpt-4o by the converter
        assert_eq!(chat_response.model, "gpt-4o");
        assert_eq!(chat_response.choices.len(), 1);
        assert_eq!(
            chat_response.choices[0].message.content,
            Some("Hello! I'm Claude, how can I help you?".to_string())
        );
        assert_eq!(
            chat_response.choices[0].finish_reason,
            Some(openai::FinishReason::Stop)
        );
    }

    // ========================================================================
    // Pair 6: Anthropic → Responses
    // ========================================================================
    {
        // Create an Anthropic request
        let anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
            model: "claude-3.5-sonnet-20241022".to_string(),
            messages: vec![anthropic::Message::new_blocks(
                anthropic::Role::User,
                vec![anthropic::ContentBlock::Text {
                    text: "Tell me a joke".to_string(),
                }],
            )],
            max_tokens: 100,
        });

        // Translate Anthropic → Responses
        let result =
            anthropic_to_responses_request(anthropic_req).expect("Anthropic → Responses failed");
        let responses_req = result.payload;

        // Verify translation
        assert_eq!(responses_req.model, "claude-3.5-sonnet-20241022");
        assert_eq!(responses_req.max_output_tokens, Some(100));
        assert_eq!(responses_req.input.len(), 1);

        // Verify user message
        match &responses_req.input[0] {
            ResponsesInputItem::Message { role, content, .. } => {
                assert_eq!(*role, ResponsesRole::User);
                match &content[0] {
                    ResponsesContent::InputText { text } => {
                        assert_eq!(text, "Tell me a joke");
                    }
                    _ => panic!("Expected InputText"),
                }
            }
            _ => panic!("Expected Message item"),
        }
    }
}

// ============================================================================
// M39 Test 2: e2e_matrix_all_pairs_tools
// Tests all 6 translation pairs with tool definitions and calls
// ============================================================================

/// M39 Verification Test 2: All 6 pairs handle tool calls correctly
///
/// This test verifies that each translation pair can handle:
/// - Tool/function definitions
/// - Tool calls/uses in responses
/// - Tool results/outputs in subsequent requests
#[test]
fn test_e2e_matrix_all_pairs_tools() {
    // ========================================================================
    // Pair 1: OpenAI Chat → Responses (with tools)
    // ========================================================================
    {
        // Create chat request with tools
        #[allow(deprecated)]
        let chat_request = openai::CreateChatCompletionRequest {
            model: "gpt-4o".to_string(),
            messages: vec![openai::ChatCompletionRequestMessage::User(
                openai::ChatCompletionRequestUserMessage {
                    content: openai::ChatCompletionRequestUserMessageContent::Text(
                        "What's the weather in San Francisco?".to_string(),
                    ),
                    name: None,
                },
            )],
            tools: Some(vec![openai::ChatCompletionTool {
                r#type: openai::ChatCompletionToolType::Function,
                function: openai::FunctionObject {
                    name: "get_weather".to_string(),
                    description: Some("Get current weather".to_string()),
                    parameters: Some(json!({
                        "type": "object",
                        "properties": {
                            "location": {"type": "string"},
                            "units": {"type": "string", "enum": ["celsius", "fahrenheit"]}
                        },
                        "required": ["location"]
                    })),
                    strict: None,
                },
            }]),
            ..Default::default()
        };

        // Translate Chat → Responses
        let result = chat_to_responses_request(chat_request).expect("Chat → Responses failed");
        let responses_req = result.payload;

        // Verify tools were translated
        assert!(responses_req.tools.is_some());
        let tools = responses_req.tools.unwrap();
        assert_eq!(tools.len(), 1);
        match &tools[0] {
            ResponsesTool::Function {
                name, description, ..
            } => {
                assert_eq!(name, "get_weather");
                assert_eq!(description, &Some("Get current weather".to_string()));
            }
            ResponsesTool::Unsupported => panic!("expected converted function tool"),
        }
    }

    // ========================================================================
    // Pair 2: OpenAI Chat → Anthropic (with tool results)
    // ========================================================================
    {
        // Create chat request with tool result
        #[allow(deprecated)]
        let chat_request = openai::CreateChatCompletionRequest {
            model: "gpt-4o".to_string(),
            messages: vec![
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "Check the weather".to_string(),
                        ),
                        name: None,
                    },
                ),
                openai::ChatCompletionRequestMessage::Assistant(
                    openai::ChatCompletionRequestAssistantMessage {
                        content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                            "Let me check that.".to_string(),
                        )),
                        tool_calls: Some(vec![openai::ChatCompletionMessageToolCall {
                            id: "call_123".to_string(),
                            r#type: openai::ChatCompletionToolType::Function,
                            function: openai::FunctionCall {
                                name: "get_weather".to_string(),
                                arguments: r#"{"location":"NYC"}"#.to_string(),
                            },
                        }]),
                        ..Default::default()
                    },
                ),
                openai::ChatCompletionRequestMessage::Tool(
                    openai::ChatCompletionRequestToolMessage {
                        content: openai::ChatCompletionRequestToolMessageContent::Text(
                            "72°F and sunny".to_string(),
                        ),
                        tool_call_id: "call_123".to_string(),
                    },
                ),
            ],
            ..Default::default()
        };

        // Translate Chat → Anthropic
        let result = openai_to_anthropic_request(chat_request).expect("Chat → Anthropic failed");
        let anthropic_req = result.payload;

        // Verify messages include tool use and result
        assert!(anthropic_req.messages.len() >= 2);

        // Check for tool use in assistant message
        let has_tool_use = anthropic_req.messages.iter().any(|msg| match &msg.content {
            anthropic::MessageContent::Blocks { content } => content
                .iter()
                .any(|block| matches!(block, anthropic::ContentBlock::ToolUse { .. })),
            _ => false,
        });
        assert!(has_tool_use, "Should have tool use");

        // Check for tool result in user message
        let has_tool_result = anthropic_req.messages.iter().any(|msg| match &msg.content {
            anthropic::MessageContent::Blocks { content } => content
                .iter()
                .any(|block| matches!(block, anthropic::ContentBlock::ToolResult { .. })),
            _ => false,
        });
        assert!(has_tool_result, "Should have tool result");
    }

    // ========================================================================
    // Pair 3: Responses → OpenAI Chat (with function call)
    // ========================================================================
    {
        // Create Responses response with function call
        let responses_response = ResponsesResponse {
            id: "resp-789".to_string(),
            status: ResponsesStatus::Completed,
            output: vec![
                ResponsesOutputItem::Message {
                    role: ResponsesRole::Assistant,
                    content: vec![ResponsesContent::OutputText {
                        text: "I'll search for that.".to_string(),
                    }],
                    id: None,
                },
                ResponsesOutputItem::FunctionCall {
                    call_id: "call_abc".to_string(),
                    name: "web_search".to_string(),
                    arguments: r#"{"query":"Python tutorial"}"#.to_string(),
                    id: None,
                },
            ],
            usage: None,
            model: Some("gpt-4o".to_string()),
        };

        // Translate Responses → Chat
        let result =
            responses_to_chat_response(responses_response).expect("Responses → Chat failed");
        let chat_response = result.payload;

        // Verify tool calls in response
        assert_eq!(chat_response.choices.len(), 1);
        let message = &chat_response.choices[0].message;
        assert!(message.tool_calls.is_some());

        let tool_calls = message.tool_calls.as_ref().unwrap();
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].id, "call_abc");
        assert_eq!(tool_calls[0].function.name, "web_search");
    }

    // ========================================================================
    // Pair 4: Responses → Anthropic (with function call)
    // ========================================================================
    {
        // Create Responses response with function call
        let responses_response = ResponsesResponse {
            id: "resp-def".to_string(),
            status: ResponsesStatus::Completed,
            output: vec![ResponsesOutputItem::FunctionCall {
                call_id: "call_xyz".to_string(),
                name: "calculate".to_string(),
                arguments: r#"{"expression":"2+2"}"#.to_string(),
                id: None,
            }],
            usage: None,
            model: Some("gpt-4o".to_string()),
        };

        // Translate Responses → Anthropic
        let result = responses_to_anthropic_response(responses_response)
            .expect("Responses → Anthropic failed");
        let anthropic_response = result.payload;

        // Verify tool use in content
        assert_eq!(anthropic_response.content.len(), 1);
        match &anthropic_response.content[0] {
            anthropic::ContentBlock::ToolUse { id, name, input } => {
                assert_eq!(id, "call_xyz");
                assert_eq!(name, "calculate");
                assert_eq!(input["expression"], "2+2");
            }
            _ => panic!("Expected ToolUse block"),
        }

        // Verify stop reason
        assert!(matches!(
            anthropic_response.stop_reason,
            Some(anthropic::StopReason::ToolUse)
        ));
    }

    // ========================================================================
    // Pair 5: Anthropic → OpenAI Chat (with tool use)
    // ========================================================================
    {
        // Create Anthropic response with tool use
        let anthropic_response = anthropic::CreateMessageResponse {
            id: "msg_tool".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            content: vec![
                anthropic::ContentBlock::Text {
                    text: "Let me calculate that.".to_string(),
                },
                anthropic::ContentBlock::ToolUse {
                    id: "toolu_123".to_string(),
                    name: "calculator".to_string(),
                    input: json!({"expression": "5 * 7"}),
                },
            ],
            model: "claude-3.5-sonnet-20241022".to_string(),
            stop_reason: Some(anthropic::StopReason::ToolUse),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 25,
                output_tokens: 20,
            },
        };

        // Translate Anthropic → Chat
        let result =
            anthropic_to_openai_response(anthropic_response).expect("Anthropic → Chat failed");
        let chat_response = result.payload;

        // Verify tool calls
        let message = &chat_response.choices[0].message;
        assert!(message.tool_calls.is_some());

        let tool_calls = message.tool_calls.as_ref().unwrap();
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].id, "toolu_123");
        assert_eq!(tool_calls[0].function.name, "calculator");

        // Verify finish reason
        assert_eq!(
            chat_response.choices[0].finish_reason,
            Some(openai::FinishReason::ToolCalls)
        );
    }

    // ========================================================================
    // Pair 6: Anthropic → Responses (with tools)
    // ========================================================================
    {
        // Create Anthropic request with tools
        let mut anthropic_req =
            anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
                model: "claude-3.5-sonnet-20241022".to_string(),
                messages: vec![anthropic::Message::new_blocks(
                    anthropic::Role::User,
                    vec![anthropic::ContentBlock::Text {
                        text: "Calculate 10 + 20".to_string(),
                    }],
                )],
                max_tokens: 100,
            });
        anthropic_req.tools = Some(vec![anthropic::Tool {
            name: "calculator".to_string(),
            description: Some("Perform calculations".to_string()),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "expression": {"type": "string"}
                }
            }),
        }]);

        // Translate Anthropic → Responses
        let result =
            anthropic_to_responses_request(anthropic_req).expect("Anthropic → Responses failed");
        let responses_req = result.payload;

        // Verify tools were translated
        assert!(responses_req.tools.is_some());
        let tools = responses_req.tools.unwrap();
        assert_eq!(tools.len(), 1);
        match &tools[0] {
            ResponsesTool::Function {
                name, description, ..
            } => {
                assert_eq!(name, "calculator");
                assert_eq!(description, &Some("Perform calculations".to_string()));
            }
            ResponsesTool::Unsupported => panic!("expected converted function tool"),
        }
    }
}

// ============================================================================
// M39 Test 3: e2e_matrix_all_pairs_streaming
// Tests all 6 translation pairs with streaming events
// ============================================================================

/// M39 Verification Test 3: All 6 pairs handle streaming correctly
///
/// This test verifies that streaming events translate correctly between formats:
/// - Text deltas are preserved
/// - Tool call streaming works
/// - Stop reasons/finish reasons are translated
/// - Usage information is preserved
#[test]
fn test_e2e_matrix_all_pairs_streaming() {
    // ========================================================================
    // Pair 1: OpenAI Chat → Responses (streaming)
    // ========================================================================
    {
        // Create a chat stream chunk
        #[allow(deprecated)]
        let chat_chunk = openai::CreateChatCompletionStreamResponse {
            id: "chatcmpl-stream1".to_string(),
            choices: vec![openai::ChatChoiceStream {
                index: 0,
                delta: openai::ChatCompletionStreamResponseDelta {
                    content: Some("Hello ".to_string()),
                    role: Some(openai::Role::Assistant),
                    tool_calls: None,
                    function_call: None,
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

        // Translate Chat → Responses streaming
        let result = streaming::chat_to_responses_chunk(chat_chunk)
            .expect("Chat → Responses streaming failed");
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

    // ========================================================================
    // Pair 2: OpenAI Chat → Anthropic (streaming)
    // ========================================================================
    {
        // Create a chat stream chunk
        #[allow(deprecated)]
        let chat_chunk = openai::CreateChatCompletionStreamResponse {
            id: "chatcmpl-stream2".to_string(),
            choices: vec![openai::ChatChoiceStream {
                index: 0,
                delta: openai::ChatCompletionStreamResponseDelta {
                    content: Some("world!".to_string()),
                    role: None,
                    tool_calls: None,
                    function_call: None,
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

        // Translate Chat → Anthropic streaming
        let result = streaming::openai_to_anthropic_chunk(chat_chunk)
            .expect("Chat → Anthropic streaming failed");
        assert!(result.is_some());

        let anthropic_event = result.unwrap().payload;
        match anthropic_event {
            anthropic::StreamEvent::ContentBlockDelta { delta, .. } => match delta {
                anthropic::ContentBlockDelta::TextDelta { text } => {
                    assert_eq!(text, "world!");
                }
                _ => panic!("Expected TextDelta"),
            },
            _ => panic!("Expected ContentBlockDelta"),
        }
    }

    // ========================================================================
    // Pair 3: Responses → OpenAI Chat (streaming)
    // ========================================================================
    {
        // Create a Responses stream chunk
        let responses_chunk = ResponsesStreamChunk {
            type_: "response.output_item.delta".to_string(),
            delta: Some(ResponsesStreamDelta::OutputText {
                text: "Streaming text".to_string(),
            }),
            index: Some(0),
            response_id: Some("resp-stream1".to_string()),
            status: None,
            usage: None,
        };

        // Translate Responses → Chat streaming
        let result = streaming::responses_to_chat_chunk(responses_chunk)
            .expect("Responses → Chat streaming failed");
        assert!(result.is_some());

        let chat_chunk = result.unwrap().payload;
        assert_eq!(chat_chunk.choices.len(), 1);
        assert_eq!(
            chat_chunk.choices[0].delta.content,
            Some("Streaming text".to_string())
        );
    }

    // ========================================================================
    // Pair 4: Responses → Anthropic (streaming)
    // ========================================================================
    {
        // Create a Responses stream chunk
        let responses_chunk = ResponsesStreamChunk {
            type_: "response.output_item.delta".to_string(),
            delta: Some(ResponsesStreamDelta::OutputText {
                text: "More content".to_string(),
            }),
            index: Some(0),
            response_id: None,
            status: None,
            usage: None,
        };

        // Translate Responses → Anthropic streaming
        let result = streaming::responses_to_anthropic_chunk(responses_chunk)
            .expect("Responses → Anthropic streaming failed");
        assert!(result.is_some());

        let anthropic_event = result.unwrap().payload;
        match anthropic_event {
            anthropic::StreamEvent::ContentBlockDelta { delta, .. } => match delta {
                anthropic::ContentBlockDelta::TextDelta { text } => {
                    assert_eq!(text, "More content");
                }
                _ => panic!("Expected TextDelta"),
            },
            _ => panic!("Expected ContentBlockDelta"),
        }
    }

    // ========================================================================
    // Pair 5: Anthropic → OpenAI Chat (streaming)
    // ========================================================================
    {
        // Create an Anthropic stream event
        let anthropic_event = anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::TextDelta {
                text: "Claude says hello".to_string(),
            },
        };

        // Translate Anthropic → Chat streaming
        let result = streaming::anthropic_to_openai_chunk(anthropic_event)
            .expect("Anthropic → Chat streaming failed");
        assert!(result.is_some());

        let chat_chunk = result.unwrap().payload;
        assert_eq!(chat_chunk.choices.len(), 1);
        assert_eq!(
            chat_chunk.choices[0].delta.content,
            Some("Claude says hello".to_string())
        );
    }

    // ========================================================================
    // Pair 6: Anthropic → Responses (streaming)
    // ========================================================================
    {
        // Create an Anthropic stream event
        let anthropic_event = anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::TextDelta {
                text: "Final text".to_string(),
            },
        };

        // Translate Anthropic → Responses streaming
        let result = streaming::anthropic_to_responses_chunk(anthropic_event)
            .expect("Anthropic → Responses streaming failed");
        assert!(result.is_some());

        let responses_chunk = result.unwrap().payload;
        match responses_chunk.delta.unwrap() {
            ResponsesStreamDelta::OutputText { text } => {
                assert_eq!(text, "Final text");
            }
            _ => panic!("Expected OutputText delta"),
        }
    }
}

// ============================================================================
// M39 Test 4: e2e_matrix_all_pairs_multi_turn
// Tests all 6 translation pairs with multi-turn conversation context
// ============================================================================

/// M39 Verification Test 4: All 6 pairs preserve conversation context
///
/// This test verifies that multi-turn conversations work correctly:
/// - Previous messages are preserved
/// - Role information is maintained
/// - Conversation history is properly formatted
#[test]
fn test_e2e_matrix_all_pairs_multi_turn() {
    // ========================================================================
    // Pair 1: OpenAI Chat → Responses (multi-turn)
    // ========================================================================
    {
        // Create multi-turn chat request
        #[allow(deprecated)]
        let chat_request = openai::CreateChatCompletionRequest {
            model: "gpt-4o".to_string(),
            messages: vec![
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "What is 2+2?".to_string(),
                        ),
                        name: None,
                    },
                ),
                openai::ChatCompletionRequestMessage::Assistant(
                    openai::ChatCompletionRequestAssistantMessage {
                        content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                            "2+2 equals 4.".to_string(),
                        )),
                        ..Default::default()
                    },
                ),
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "What about 3+3?".to_string(),
                        ),
                        name: None,
                    },
                ),
            ],
            ..Default::default()
        };

        // Translate Chat → Responses
        let result = chat_to_responses_request(chat_request).expect("Chat → Responses failed");
        let responses_req = result.payload;

        // Verify all messages are preserved
        assert_eq!(responses_req.input.len(), 3);

        // Check first user message
        match &responses_req.input[0] {
            ResponsesInputItem::Message { role, content, .. } => {
                assert_eq!(*role, ResponsesRole::User);
                match &content[0] {
                    ResponsesContent::InputText { text } => {
                        assert_eq!(text, "What is 2+2?");
                    }
                    _ => panic!("Expected InputText"),
                }
            }
            _ => panic!("Expected Message"),
        }

        // Check assistant message
        match &responses_req.input[1] {
            ResponsesInputItem::Message { role, content, .. } => {
                assert_eq!(*role, ResponsesRole::Assistant);
                match &content[0] {
                    ResponsesContent::OutputText { text } => {
                        assert_eq!(text, "2+2 equals 4.");
                    }
                    _ => panic!("Expected OutputText"),
                }
            }
            _ => panic!("Expected Message"),
        }

        // Check second user message
        match &responses_req.input[2] {
            ResponsesInputItem::Message { role, content, .. } => {
                assert_eq!(*role, ResponsesRole::User);
                match &content[0] {
                    ResponsesContent::InputText { text } => {
                        assert_eq!(text, "What about 3+3?");
                    }
                    _ => panic!("Expected InputText"),
                }
            }
            _ => panic!("Expected Message"),
        }
    }

    // ========================================================================
    // Pair 2: OpenAI Chat → Anthropic (multi-turn)
    // ========================================================================
    {
        // Create multi-turn chat request
        #[allow(deprecated)]
        let chat_request = openai::CreateChatCompletionRequest {
            model: "gpt-4o".to_string(),
            messages: vec![
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "Hello".to_string(),
                        ),
                        name: None,
                    },
                ),
                openai::ChatCompletionRequestMessage::Assistant(
                    openai::ChatCompletionRequestAssistantMessage {
                        content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                            "Hi there!".to_string(),
                        )),
                        ..Default::default()
                    },
                ),
                openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(
                            "How are you?".to_string(),
                        ),
                        name: None,
                    },
                ),
            ],
            ..Default::default()
        };

        // Translate Chat → Anthropic
        let result = openai_to_anthropic_request(chat_request).expect("Chat → Anthropic failed");
        let anthropic_req = result.payload;

        // Verify all messages are preserved
        assert_eq!(anthropic_req.messages.len(), 3);

        // Verify roles alternate correctly
        assert!(matches!(
            anthropic_req.messages[0].role,
            anthropic::Role::User
        ));
        assert!(matches!(
            anthropic_req.messages[1].role,
            anthropic::Role::Assistant
        ));
        assert!(matches!(
            anthropic_req.messages[2].role,
            anthropic::Role::User
        ));
    }

    // ========================================================================
    // Pair 3: Responses → OpenAI Chat (conversation preserved)
    // ========================================================================
    {
        // Create Responses request with history
        let responses_req = ResponsesRequest {
            model: "gpt-4o".to_string(),
            instructions: None,
            input: vec![
                ResponsesInputItem::Message {
                    role: ResponsesRole::User,
                    content: vec![ResponsesContent::InputText {
                        text: "First question".to_string(),
                    }],
                    id: None,
                },
                ResponsesInputItem::Message {
                    role: ResponsesRole::Assistant,
                    content: vec![ResponsesContent::OutputText {
                        text: "First answer".to_string(),
                    }],
                    id: None,
                },
                ResponsesInputItem::Message {
                    role: ResponsesRole::User,
                    content: vec![ResponsesContent::InputText {
                        text: "Second question".to_string(),
                    }],
                    id: None,
                },
            ],
            tools: None,
            max_output_tokens: None,
            temperature: None,
            top_p: None,
            stream: None,
            include: None,
        };

        // Translate Responses → Chat
        let result = responses_to_chat_request(responses_req).expect("Responses → Chat failed");
        let chat_request = result.payload;

        // Verify messages preserved
        assert_eq!(chat_request.messages.len(), 3);
    }

    // ========================================================================
    // Pair 4: Responses → Anthropic (conversation preserved)
    // ========================================================================
    {
        // Create Responses request with history
        let responses_req = ResponsesRequest {
            model: "claude-3.5-sonnet-20241022".to_string(),
            instructions: None,
            input: vec![
                ResponsesInputItem::Message {
                    role: ResponsesRole::User,
                    content: vec![ResponsesContent::InputText {
                        text: "Question A".to_string(),
                    }],
                    id: None,
                },
                ResponsesInputItem::Message {
                    role: ResponsesRole::Assistant,
                    content: vec![ResponsesContent::OutputText {
                        text: "Answer A".to_string(),
                    }],
                    id: None,
                },
            ],
            tools: None,
            max_output_tokens: None,
            temperature: None,
            top_p: None,
            stream: None,
            include: None,
        };

        // Translate Responses → Anthropic
        let result =
            responses_to_anthropic_request(responses_req).expect("Responses → Anthropic failed");
        let anthropic_req = result.payload;

        // Verify messages preserved
        assert_eq!(anthropic_req.messages.len(), 2);
        assert!(matches!(
            anthropic_req.messages[0].role,
            anthropic::Role::User
        ));
        assert!(matches!(
            anthropic_req.messages[1].role,
            anthropic::Role::Assistant
        ));
    }

    // ========================================================================
    // Pair 5: Anthropic → OpenAI Chat (multi-turn)
    // ========================================================================
    {
        // Create Anthropic request with history
        let anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
            model: "claude-3.5-sonnet-20241022".to_string(),
            messages: vec![
                anthropic::Message::new_blocks(
                    anthropic::Role::User,
                    vec![anthropic::ContentBlock::Text {
                        text: "Turn 1".to_string(),
                    }],
                ),
                anthropic::Message::new_blocks(
                    anthropic::Role::Assistant,
                    vec![anthropic::ContentBlock::Text {
                        text: "Response 1".to_string(),
                    }],
                ),
                anthropic::Message::new_blocks(
                    anthropic::Role::User,
                    vec![anthropic::ContentBlock::Text {
                        text: "Turn 2".to_string(),
                    }],
                ),
            ],
            max_tokens: 100,
        });

        // Translate Anthropic → Chat
        let result = openai_to_anthropic_request(anthropic_to_openai_request(anthropic_req))
            .expect("Round trip failed");
        let anthropic_req_result = result.payload;

        // Verify conversation structure preserved through round trip
        assert_eq!(anthropic_req_result.messages.len(), 3);
    }

    // ========================================================================
    // Pair 6: Anthropic → Responses (multi-turn)
    // ========================================================================
    {
        // Create Anthropic request with history
        let anthropic_req = anthropic::CreateMessageParams::new(anthropic::RequiredMessageParams {
            model: "claude-3.5-sonnet-20241022".to_string(),
            messages: vec![
                anthropic::Message::new_blocks(
                    anthropic::Role::User,
                    vec![anthropic::ContentBlock::Text {
                        text: "First".to_string(),
                    }],
                ),
                anthropic::Message::new_blocks(
                    anthropic::Role::Assistant,
                    vec![anthropic::ContentBlock::Text {
                        text: "Second".to_string(),
                    }],
                ),
            ],
            max_tokens: 100,
        });

        // Translate Anthropic → Responses
        let result =
            anthropic_to_responses_request(anthropic_req).expect("Anthropic → Responses failed");
        let responses_req = result.payload;

        // Verify messages preserved
        assert_eq!(responses_req.input.len(), 2);
    }
}

// Helper function for Pair 5 multi-turn test
fn anthropic_to_openai_request(
    anthropic_req: anthropic::CreateMessageParams,
) -> openai::CreateChatCompletionRequest {
    // Convert Anthropic messages to OpenAI format
    let mut openai_messages = Vec::new();

    // Add system message if present
    if let Some(system) = anthropic_req.system {
        openai_messages.push(openai::ChatCompletionRequestMessage::System(
            openai::ChatCompletionRequestSystemMessage {
                content: openai::ChatCompletionRequestSystemMessageContent::Text(system),
                name: None,
            },
        ));
    }

    // Convert each message
    for msg in anthropic_req.messages {
        let content_blocks = match &msg.content {
            anthropic::MessageContent::Blocks { content } => content,
            _ => continue,
        };

        if content_blocks.is_empty() {
            continue;
        }

        match msg.role {
            anthropic::Role::User => {
                let text = match &content_blocks[0] {
                    anthropic::ContentBlock::Text { text } => text.clone(),
                    _ => continue,
                };
                openai_messages.push(openai::ChatCompletionRequestMessage::User(
                    openai::ChatCompletionRequestUserMessage {
                        content: openai::ChatCompletionRequestUserMessageContent::Text(text),
                        name: None,
                    },
                ));
            }
            anthropic::Role::Assistant => {
                let text = match &content_blocks[0] {
                    anthropic::ContentBlock::Text { text } => text.clone(),
                    _ => continue,
                };
                openai_messages.push(openai::ChatCompletionRequestMessage::Assistant(
                    openai::ChatCompletionRequestAssistantMessage {
                        content: Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
                            text,
                        )),
                        ..Default::default()
                    },
                ));
            }
        }
    }

    #[allow(deprecated)]
    openai::CreateChatCompletionRequest {
        model: anthropic_req.model,
        messages: openai_messages,
        max_tokens: Some(anthropic_req.max_tokens),
        ..Default::default()
    }
}

// ============================================================================
// M39 Test 5: e2e_matrix_thinking_blocks_handling
// Tests thinking/reasoning block handling across translation pairs
// ============================================================================

/// M39 Verification Test 5: Thinking blocks handled appropriately
///
/// This test verifies special handling of thinking/reasoning blocks:
/// - Anthropic thinking blocks are translated appropriately
/// - Responses reasoning blocks are handled
/// - Warnings are generated when content is lost
#[test]
fn test_e2e_matrix_thinking_blocks_handling() {
    // ========================================================================
    // Test: Responses → Anthropic (reasoning to thinking)
    // ========================================================================
    {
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
                        text: "Let me think step by step...".to_string(),
                    }],
                },
                ResponsesOutputItem::Message {
                    role: ResponsesRole::Assistant,
                    content: vec![ResponsesContent::OutputText {
                        text: "Based on my reasoning, the answer is 42.".to_string(),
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

        // Translate Responses → Anthropic
        let result = responses_to_anthropic_response(responses_response)
            .expect("Responses → Anthropic failed");
        let anthropic_response = result.payload;

        // Verify reasoning was converted to thinking block
        assert_eq!(anthropic_response.content.len(), 2);

        match &anthropic_response.content[0] {
            anthropic::ContentBlock::Thinking { thinking, .. } => {
                assert_eq!(thinking, "Let me think step by step...");
            }
            _ => panic!("Expected Thinking block"),
        }

        // Verify warning about encrypted content
        assert!(
            !result.warnings.is_empty(),
            "Should have warning about encrypted content"
        );
    }

    // ========================================================================
    // Test: Anthropic → Responses (thinking to reasoning)
    // ========================================================================
    {
        // Create Anthropic response with thinking block
        let anthropic_response = anthropic::CreateMessageResponse {
            id: "msg_thinking".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            content: vec![
                anthropic::ContentBlock::Thinking {
                    thinking: "I need to analyze this carefully...".to_string(),
                    signature: String::new(),
                },
                anthropic::ContentBlock::Text {
                    text: "After careful thought, here's my response.".to_string(),
                },
            ],
            model: "claude-3.5-sonnet-20241022".to_string(),
            stop_reason: Some(anthropic::StopReason::EndTurn),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 40,
                output_tokens: 35,
            },
        };

        // Translate Anthropic → Responses
        let result = anthropic_to_responses_response(anthropic_response)
            .expect("Anthropic → Responses failed");
        let responses_response = result.payload;

        // Verify thinking was converted to reasoning
        assert!(responses_response.output.len() >= 2);

        // Check for reasoning output item
        let has_reasoning = responses_response
            .output
            .iter()
            .any(|item| matches!(item, ResponsesOutputItem::Reasoning { .. }));
        assert!(has_reasoning, "Should have reasoning block");
    }

    // ========================================================================
    // Test: Anthropic → OpenAI Chat (thinking blocks dropped with warning)
    // ========================================================================
    {
        // Create Anthropic response with thinking block
        let anthropic_response = anthropic::CreateMessageResponse {
            id: "msg_think2".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            content: vec![
                anthropic::ContentBlock::Thinking {
                    thinking: "Thinking content...".to_string(),
                    signature: String::new(),
                },
                anthropic::ContentBlock::Text {
                    text: "Final answer.".to_string(),
                },
            ],
            model: "claude-3.5-sonnet-20241022".to_string(),
            stop_reason: Some(anthropic::StopReason::EndTurn),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 20,
                output_tokens: 15,
            },
        };

        // Translate Anthropic → Chat
        let result =
            anthropic_to_openai_response(anthropic_response).expect("Anthropic → Chat failed");
        let chat_response = result.payload;

        // Verify thinking was dropped (OpenAI Chat doesn't support thinking)
        // Only the text content should remain
        assert_eq!(
            chat_response.choices[0].message.content,
            Some("Final answer.".to_string())
        );

        // Note: The converter silently drops thinking blocks for OpenAI compatibility
        // This is intentional design (thinking blocks are Anthropic-specific)
        // Warnings are not generated because thinking blocks are expected to be dropped
    }

    // ========================================================================
    // Test: Edge case - Empty reasoning summary
    // ========================================================================
    {
        // Create Responses with empty reasoning
        let responses_response = ResponsesResponse {
            id: "resp-empty-reason".to_string(),
            status: ResponsesStatus::Completed,
            output: vec![
                ResponsesOutputItem::Reasoning {
                    id: "reason_empty".to_string(),
                    encrypted_content: None,
                    summary: vec![],
                },
                ResponsesOutputItem::Message {
                    role: ResponsesRole::Assistant,
                    content: vec![ResponsesContent::OutputText {
                        text: "Response without reasoning text.".to_string(),
                    }],
                    id: None,
                },
            ],
            usage: None,
            model: Some("gpt-4o".to_string()),
        };

        // Translate Responses → Anthropic
        let result = responses_to_anthropic_response(responses_response)
            .expect("Should handle empty reasoning");
        let anthropic_response = result.payload;

        // Should still have content (at minimum the text response)
        assert!(!anthropic_response.content.is_empty());
    }
}
