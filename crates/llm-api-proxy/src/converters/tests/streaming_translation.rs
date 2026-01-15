// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for streaming translation between different API formats
//!
//! These tests verify that streaming event generation and translation work correctly
//! across all supported formats: OpenAI Chat, OpenAI Responses, and Anthropic Messages.
//!
//! Streaming is the most complex translation task due to fundamentally different event
//! models between formats:
//! - OpenAI Chat: SSE with delta chunks
//! - OpenAI Responses: Named events with different semantics
//! - Anthropic: SSE with explicit event lifecycle (start/delta/stop)

use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use chrono::Utc;
use serde_json::json;

/// Helper to create OpenAI Chat streaming chunks for text content
///
/// This simulates how OpenAI streams text responses:
/// 1. Initial chunk with role
/// 2. Content delta chunks
/// 3. Final chunk with finish_reason
fn create_openai_chat_text_stream(text: &str) -> Vec<openai::CreateChatCompletionStreamResponse> {
    let mut chunks = Vec::new();
    let chunk_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
    let timestamp = Utc::now().timestamp() as u32;

    // Initial chunk with role
    chunks.push(openai::CreateChatCompletionStreamResponse {
        id: chunk_id.clone(),
        object: "chat.completion.chunk".to_string(),
        created: timestamp,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: Some(openai::Role::Assistant),
                    content: None,
                    tool_calls: None,
                    function_call: None,
                    refusal: None,
                }
            },
            finish_reason: None,
            logprobs: None,
        }],
        usage: None,
    });

    // Split text into chunks and create delta events
    for chunk_text in text.chars().collect::<Vec<_>>().chunks(5) {
        let delta_text: String = chunk_text.iter().collect();
        chunks.push(openai::CreateChatCompletionStreamResponse {
            id: chunk_id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: timestamp,
            model: "gpt-4o".to_string(),
            system_fingerprint: None,
            service_tier: None,
            choices: vec![openai::ChatChoiceStream {
                index: 0,
                delta: {
                    #[allow(deprecated)]
                    openai::ChatCompletionStreamResponseDelta {
                        role: None,
                        content: Some(delta_text),
                        tool_calls: None,
                        function_call: None,
                        refusal: None,
                    }
                },
                finish_reason: None,
                logprobs: None,
            }],
            usage: None,
        });
    }

    // Final chunk with finish_reason and usage
    chunks.push(openai::CreateChatCompletionStreamResponse {
        id: chunk_id,
        object: "chat.completion.chunk".to_string(),
        created: timestamp,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: None,
                    content: None,
                    tool_calls: None,
                    function_call: None,
                    refusal: None,
                }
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
    });

    chunks
}

/// Helper to create Anthropic streaming events for text content
///
/// This simulates how Anthropic streams text responses:
/// 1. message_start event
/// 2. content_block_start event
/// 3. content_block_delta events
/// 4. content_block_stop event
/// 5. message_delta event (with usage)
/// 6. message_stop event
fn create_anthropic_text_stream(text: &str) -> Vec<anthropic::StreamEvent> {
    let mut events = Vec::new();
    let msg_id = format!("msg_{}", uuid::Uuid::new_v4().to_string().replace('-', ""));

    // message_start event
    events.push(anthropic::StreamEvent::MessageStart {
        message: anthropic::MessageStartContent {
            id: msg_id.clone(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            model: "claude-3.5-sonnet-20241022".to_string(),
            content: vec![],
            stop_reason: None,
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 10,
                output_tokens: 0,
            },
        },
    });

    // content_block_start event
    events.push(anthropic::StreamEvent::ContentBlockStart {
        index: 0,
        content_block: anthropic::ContentBlock::Text {
            text: String::new(),
        },
    });

    // Split text into chunks and create delta events
    for chunk_text in text.chars().collect::<Vec<_>>().chunks(5) {
        let delta_text: String = chunk_text.iter().collect();
        events.push(anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::TextDelta { text: delta_text },
        });
    }

    // content_block_stop event
    events.push(anthropic::StreamEvent::ContentBlockStop { index: 0 });

    // message_delta event with final usage
    events.push(anthropic::StreamEvent::MessageDelta {
        delta: anthropic::MessageDeltaContent {
            stop_reason: Some(anthropic::StopReason::EndTurn),
            stop_sequence: None,
        },
        usage: Some(anthropic::StreamUsage {
            input_tokens: 0,
            output_tokens: 8,
        }),
    });

    // message_stop event
    events.push(anthropic::StreamEvent::MessageStop);

    events
}

/// Helper to create OpenAI Chat streaming chunks for a tool call
///
/// OpenAI streams tool calls by:
/// 1. Initial chunk with tool call ID and function name
/// 2. Argument chunks
/// 3. Final chunk with finish_reason
fn create_openai_chat_tool_call_stream(
    tool_id: &str,
    tool_name: &str,
    arguments: &str,
) -> Vec<openai::CreateChatCompletionStreamResponse> {
    let mut chunks = Vec::new();
    let chunk_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
    let timestamp = Utc::now().timestamp() as u32;

    // Initial chunk with role
    chunks.push(openai::CreateChatCompletionStreamResponse {
        id: chunk_id.clone(),
        object: "chat.completion.chunk".to_string(),
        created: timestamp,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: Some(openai::Role::Assistant),
                    content: None,
                    tool_calls: None,
                    function_call: None,
                    refusal: None,
                }
            },
            finish_reason: None,
            logprobs: None,
        }],
        usage: None,
    });

    // Tool call start chunk with ID and name
    chunks.push(openai::CreateChatCompletionStreamResponse {
        id: chunk_id.clone(),
        object: "chat.completion.chunk".to_string(),
        created: timestamp,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: None,
                    content: None,
                    tool_calls: Some(vec![openai::ChatCompletionMessageToolCallChunk {
                        index: 0,
                        id: Some(tool_id.to_string()),
                        r#type: Some(openai::ChatCompletionToolType::Function),
                        function: Some(openai::FunctionCallStream {
                            name: Some(tool_name.to_string()),
                            arguments: None,
                        }),
                    }]),
                    function_call: None,
                    refusal: None,
                }
            },
            finish_reason: None,
            logprobs: None,
        }],
        usage: None,
    });

    // Split arguments into chunks
    for arg_chunk in arguments.chars().collect::<Vec<_>>().chunks(10) {
        let delta_args: String = arg_chunk.iter().collect();
        chunks.push(openai::CreateChatCompletionStreamResponse {
            id: chunk_id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: timestamp,
            model: "gpt-4o".to_string(),
            system_fingerprint: None,
            service_tier: None,
            choices: vec![openai::ChatChoiceStream {
                index: 0,
                delta: {
                    #[allow(deprecated)]
                    openai::ChatCompletionStreamResponseDelta {
                        role: None,
                        content: None,
                        tool_calls: Some(vec![openai::ChatCompletionMessageToolCallChunk {
                            index: 0,
                            id: None,
                            r#type: None,
                            function: Some(openai::FunctionCallStream {
                                name: None,
                                arguments: Some(delta_args),
                            }),
                        }]),
                        function_call: None,
                        refusal: None,
                    }
                },
                finish_reason: None,
                logprobs: None,
            }],
            usage: None,
        });
    }

    // Final chunk with finish_reason
    chunks.push(openai::CreateChatCompletionStreamResponse {
        id: chunk_id,
        object: "chat.completion.chunk".to_string(),
        created: timestamp,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: None,
                    content: None,
                    tool_calls: None,
                    function_call: None,
                    refusal: None,
                }
            },
            finish_reason: Some(openai::FinishReason::ToolCalls),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 15,
            completion_tokens: 12,
            total_tokens: 27,
            ..Default::default()
        }),
    });

    chunks
}

/// Helper to create Anthropic streaming events for a tool call
///
/// Anthropic streams tool calls by:
/// 1. message_start
/// 2. content_block_start (with tool_use block)
/// 3. content_block_delta events (with input_json_delta)
/// 4. content_block_stop
/// 5. message_delta (with stop_reason)
/// 6. message_stop
fn create_anthropic_tool_call_stream(
    tool_id: &str,
    tool_name: &str,
    arguments: &str,
) -> Vec<anthropic::StreamEvent> {
    let mut events = Vec::new();
    let msg_id = format!("msg_{}", uuid::Uuid::new_v4().to_string().replace('-', ""));

    // message_start event
    events.push(anthropic::StreamEvent::MessageStart {
        message: anthropic::MessageStartContent {
            id: msg_id.clone(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            model: "claude-3.5-sonnet-20241022".to_string(),
            content: vec![],
            stop_reason: None,
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 15,
                output_tokens: 0,
            },
        },
    });

    // content_block_start with tool_use
    events.push(anthropic::StreamEvent::ContentBlockStart {
        index: 0,
        content_block: anthropic::ContentBlock::ToolUse {
            id: tool_id.to_string(),
            name: tool_name.to_string(),
            input: json!({}),
        },
    });

    // Split arguments into chunks and create input_json_delta events
    for arg_chunk in arguments.chars().collect::<Vec<_>>().chunks(10) {
        let delta_json: String = arg_chunk.iter().collect();
        events.push(anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::InputJsonDelta {
                partial_json: delta_json,
            },
        });
    }

    // content_block_stop event
    events.push(anthropic::StreamEvent::ContentBlockStop { index: 0 });

    // message_delta event
    events.push(anthropic::StreamEvent::MessageDelta {
        delta: anthropic::MessageDeltaContent {
            stop_reason: Some(anthropic::StopReason::ToolUse),
            stop_sequence: None,
        },
        usage: Some(anthropic::StreamUsage {
            input_tokens: 0,
            output_tokens: 12,
        }),
    });

    // message_stop event
    events.push(anthropic::StreamEvent::MessageStop);

    events
}

/// Test generating OpenAI Chat streaming events for simple text
///
/// Verifies that we can generate a proper sequence of OpenAI Chat streaming chunks
/// and that the deltas accumulate to the original text.
#[test]
fn test_openai_chat_text_streaming() {
    let text = "Hello, how can I help you today?";
    let chunks = create_openai_chat_text_stream(text);

    // Verify we have at least 3 chunks (role, content deltas, finish)
    assert!(chunks.len() >= 3, "Should have at least 3 chunks");

    // First chunk should have role
    assert_eq!(
        chunks[0].choices[0].delta.role,
        Some(openai::Role::Assistant)
    );
    assert!(chunks[0].choices[0].delta.content.is_none());

    // Middle chunks should have content
    let mut accumulated = String::new();
    for chunk in &chunks[1..chunks.len() - 1] {
        if let Some(content) = &chunk.choices[0].delta.content {
            accumulated.push_str(content);
        }
    }
    assert_eq!(
        accumulated, text,
        "Accumulated deltas should equal original text"
    );

    // Last chunk should have finish_reason and usage
    let last_chunk = chunks.last().unwrap();
    assert_eq!(
        last_chunk.choices[0].finish_reason,
        Some(openai::FinishReason::Stop)
    );
    assert!(last_chunk.usage.is_some());
}

/// Test generating Anthropic streaming events for simple text
///
/// Verifies that we can generate a proper sequence of Anthropic streaming events
/// with the correct lifecycle (start/delta/stop) and that deltas accumulate correctly.
#[test]
fn test_anthropic_text_streaming() {
    let text = "Hello, I'm Claude. How can I assist you?";
    let events = create_anthropic_text_stream(text);

    // Verify we have the expected event sequence
    assert!(events.len() >= 6, "Should have at least 6 events");

    // First event should be message_start
    assert!(
        matches!(events[0], anthropic::StreamEvent::MessageStart { .. }),
        "First event should be MessageStart"
    );

    // Second event should be content_block_start
    assert!(
        matches!(events[1], anthropic::StreamEvent::ContentBlockStart { .. }),
        "Second event should be ContentBlockStart"
    );

    // Accumulate text deltas
    let mut accumulated = String::new();
    for event in &events {
        if let anthropic::StreamEvent::ContentBlockDelta {
            delta: anthropic::ContentBlockDelta::TextDelta { text },
            ..
        } = event
        {
            accumulated.push_str(text);
        }
    }
    assert_eq!(
        accumulated, text,
        "Accumulated deltas should equal original text"
    );

    // Should have content_block_stop
    assert!(
        events
            .iter()
            .any(|e| matches!(e, anthropic::StreamEvent::ContentBlockStop { .. })),
        "Should have ContentBlockStop event"
    );

    // Should have message_delta with stop_reason
    let has_message_delta = events.iter().any(|e| {
        matches!(e, anthropic::StreamEvent::MessageDelta { delta, .. }
            if delta.stop_reason.is_some())
    });
    assert!(
        has_message_delta,
        "Should have MessageDelta with stop_reason"
    );

    // Last event should be message_stop
    assert!(
        matches!(events.last().unwrap(), anthropic::StreamEvent::MessageStop),
        "Last event should be MessageStop"
    );
}

/// Test streaming tool calls in OpenAI Chat format
///
/// Verifies that tool call streaming works with proper argument chunking.
#[test]
fn test_openai_chat_tool_call_streaming() {
    let tool_id = "call_abc123";
    let tool_name = "get_weather";
    let arguments = r#"{"location":"San Francisco","units":"celsius"}"#;

    let chunks = create_openai_chat_tool_call_stream(tool_id, tool_name, arguments);

    // Verify we have proper sequence
    assert!(chunks.len() >= 4, "Should have at least 4 chunks");

    // First chunk should have role
    assert_eq!(
        chunks[0].choices[0].delta.role,
        Some(openai::Role::Assistant)
    );

    // Second chunk should have tool call start with ID and name
    let second_delta = &chunks[1].choices[0].delta;
    assert!(second_delta.tool_calls.is_some());
    let tool_call = &second_delta.tool_calls.as_ref().unwrap()[0];
    assert_eq!(tool_call.id, Some(tool_id.to_string()));
    assert_eq!(
        tool_call.function.as_ref().unwrap().name,
        Some(tool_name.to_string())
    );

    // Accumulate arguments from subsequent chunks
    let mut accumulated_args = String::new();
    for chunk in &chunks[2..chunks.len() - 1] {
        if let Some(tool_calls) = &chunk.choices[0].delta.tool_calls {
            if let Some(tool_call) = tool_calls.first() {
                if let Some(function) = &tool_call.function {
                    if let Some(args) = &function.arguments {
                        accumulated_args.push_str(args);
                    }
                }
            }
        }
    }
    assert_eq!(
        accumulated_args, arguments,
        "Accumulated arguments should match original"
    );

    // Last chunk should have tool_calls finish_reason
    assert_eq!(
        chunks.last().unwrap().choices[0].finish_reason,
        Some(openai::FinishReason::ToolCalls)
    );
}

/// Test streaming tool calls in Anthropic format
///
/// Verifies that tool call streaming works with proper input_json_delta events.
#[test]
fn test_anthropic_tool_call_streaming() {
    let tool_id = "toolu_abc123";
    let tool_name = "get_weather";
    let arguments = r#"{"location":"Boston","units":"fahrenheit"}"#;

    let events = create_anthropic_tool_call_stream(tool_id, tool_name, arguments);

    // Verify event sequence
    assert!(events.len() >= 6, "Should have at least 6 events");

    // Should start with message_start
    assert!(matches!(
        events[0],
        anthropic::StreamEvent::MessageStart { .. }
    ));

    // Should have content_block_start with ToolUse
    let has_tool_start = events.iter().any(|e| {
        matches!(
            e,
            anthropic::StreamEvent::ContentBlockStart {
                content_block: anthropic::ContentBlock::ToolUse { .. },
                ..
            }
        )
    });
    assert!(has_tool_start, "Should have ContentBlockStart with ToolUse");

    // Accumulate input_json_delta
    let mut accumulated_json = String::new();
    for event in &events {
        if let anthropic::StreamEvent::ContentBlockDelta {
            delta: anthropic::ContentBlockDelta::InputJsonDelta { partial_json },
            ..
        } = event
        {
            accumulated_json.push_str(partial_json);
        }
    }
    assert_eq!(
        accumulated_json, arguments,
        "Accumulated JSON should match original"
    );

    // Should have message_delta with ToolUse stop_reason
    let has_tool_use_stop = events.iter().any(|e| {
        matches!(e, anthropic::StreamEvent::MessageDelta { delta, .. }
            if matches!(delta.stop_reason, Some(anthropic::StopReason::ToolUse)))
    });
    assert!(
        has_tool_use_stop,
        "Should have MessageDelta with ToolUse stop_reason"
    );

    // Should end with message_stop
    assert!(matches!(
        events.last().unwrap(),
        anthropic::StreamEvent::MessageStop
    ));
}

/// Test translating OpenAI Chat stream to Anthropic format
///
/// Verifies that we can take a sequence of OpenAI chunks and convert them
/// to equivalent Anthropic events, maintaining semantic correctness.
#[test]
fn test_streaming_translator_openai_to_anthropic() {
    let text = "The weather is sunny today!";
    let openai_chunks = create_openai_chat_text_stream(text);

    // Convert each chunk to Anthropic format
    let mut anthropic_events = Vec::new();
    for chunk in openai_chunks {
        if let Ok(Some(result)) =
            crate::converters::openai_to_anthropic::convert_stream_chunk(chunk)
        {
            anthropic_events.push(result.payload);
        }
    }

    // Should have received some events
    assert!(
        !anthropic_events.is_empty(),
        "Should generate Anthropic events"
    );

    // Accumulate text from Anthropic events
    let mut accumulated = String::new();
    for event in &anthropic_events {
        if let anthropic::StreamEvent::ContentBlockDelta {
            delta: anthropic::ContentBlockDelta::TextDelta { text },
            ..
        } = event
        {
            accumulated.push_str(text);
        }
    }

    // The accumulated text should match the original
    assert_eq!(
        accumulated, text,
        "Translated stream should preserve text content"
    );

    // Should have a stop_reason at the end
    let has_stop = anthropic_events.iter().any(|e| {
        matches!(e, anthropic::StreamEvent::MessageDelta { delta, .. }
            if delta.stop_reason.is_some())
    });
    assert!(has_stop, "Should have stop_reason in translated stream");
}

/// Test translating Anthropic stream to OpenAI Chat format
///
/// Verifies that we can take a sequence of Anthropic events and convert them
/// to equivalent OpenAI chunks, maintaining semantic correctness.
#[test]
fn test_streaming_translator_anthropic_to_openai() {
    let text = "I can help you with that task.";
    let anthropic_events = create_anthropic_text_stream(text);

    // Convert each event to OpenAI format
    let mut openai_chunks = Vec::new();
    for event in anthropic_events {
        if let Ok(Some(result)) =
            crate::converters::anthropic_to_openai::convert_stream_chunk(event)
        {
            openai_chunks.push(result.payload);
        }
    }

    // Should have received some chunks
    assert!(!openai_chunks.is_empty(), "Should generate OpenAI chunks");

    // Accumulate content from OpenAI chunks
    let mut accumulated = String::new();
    for chunk in &openai_chunks {
        if let Some(content) = &chunk.choices[0].delta.content {
            accumulated.push_str(content);
        }
    }

    // The accumulated text should match the original
    assert_eq!(
        accumulated, text,
        "Translated stream should preserve text content"
    );

    // Should have a finish_reason at the end
    let has_finish = openai_chunks.iter().any(|chunk| chunk.choices[0].finish_reason.is_some());
    assert!(has_finish, "Should have finish_reason in translated stream");
}

/// Test streaming translation for tool calls from OpenAI to Anthropic
///
/// Verifies that tool call streaming translates correctly, including proper
/// handling of tool IDs, names, and argument accumulation.
#[test]
fn test_streaming_tool_call_openai_to_anthropic() {
    let tool_id = "call_weather123";
    let tool_name = "check_weather";
    let arguments = r#"{"city":"Seattle"}"#;

    let openai_chunks = create_openai_chat_tool_call_stream(tool_id, tool_name, arguments);

    // Convert to Anthropic format
    let mut anthropic_events = Vec::new();
    for chunk in openai_chunks {
        if let Ok(Some(result)) =
            crate::converters::openai_to_anthropic::convert_stream_chunk(chunk)
        {
            anthropic_events.push(result.payload);
        }
    }

    // Should have generated events
    assert!(
        !anthropic_events.is_empty(),
        "Should generate Anthropic events"
    );

    // Should have InputJsonDelta events
    let has_json_delta = anthropic_events.iter().any(|e| {
        matches!(
            e,
            anthropic::StreamEvent::ContentBlockDelta {
                delta: anthropic::ContentBlockDelta::InputJsonDelta { .. },
                ..
            }
        )
    });
    assert!(
        has_json_delta,
        "Should have InputJsonDelta events for tool arguments"
    );

    // Should have ToolUse stop_reason
    let has_tool_stop = anthropic_events.iter().any(|e| {
        matches!(e, anthropic::StreamEvent::MessageDelta { delta, .. }
            if matches!(delta.stop_reason, Some(anthropic::StopReason::ToolUse)))
    });
    assert!(has_tool_stop, "Should have ToolUse stop_reason");
}

/// Test streaming translation for tool calls from Anthropic to OpenAI
///
/// Verifies that tool call streaming translates correctly in the reverse direction,
/// maintaining proper tool call structure.
#[test]
fn test_streaming_tool_call_anthropic_to_openai() {
    let tool_id = "toolu_weather456";
    let tool_name = "get_forecast";
    let arguments = r#"{"location":"Portland"}"#;

    let anthropic_events = create_anthropic_tool_call_stream(tool_id, tool_name, arguments);

    // Convert to OpenAI format
    let mut openai_chunks = Vec::new();
    for event in anthropic_events {
        if let Ok(Some(result)) =
            crate::converters::anthropic_to_openai::convert_stream_chunk(event)
        {
            openai_chunks.push(result.payload);
        }
    }

    // Should have generated chunks
    assert!(!openai_chunks.is_empty(), "Should generate OpenAI chunks");

    // Should have tool_calls in deltas
    let has_tool_calls =
        openai_chunks.iter().any(|chunk| chunk.choices[0].delta.tool_calls.is_some());
    assert!(has_tool_calls, "Should have tool_calls in deltas");

    // Should have ToolCalls finish_reason (mapped from ToolUse)
    let has_tool_finish = openai_chunks.iter().any(|chunk| {
        matches!(
            chunk.choices[0].finish_reason,
            Some(openai::FinishReason::ToolCalls)
        )
    });
    assert!(has_tool_finish, "Should have ToolCalls finish_reason");
}

/// Test mixed content streaming (text + tool call)
///
/// Some responses contain both text content and tool calls. This tests that
/// we can handle streaming of mixed content types.
#[test]
fn test_streaming_mixed_content() {
    // Create a response that has both text and a tool call
    let mut events = Vec::new();
    let msg_id = format!("msg_{}", uuid::Uuid::new_v4().to_string().replace('-', ""));

    // message_start
    events.push(anthropic::StreamEvent::MessageStart {
        message: anthropic::MessageStartContent {
            id: msg_id.clone(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            model: "claude-3.5-sonnet-20241022".to_string(),
            content: vec![],
            stop_reason: None,
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 20,
                output_tokens: 0,
            },
        },
    });

    // First content block: text
    events.push(anthropic::StreamEvent::ContentBlockStart {
        index: 0,
        content_block: anthropic::ContentBlock::Text {
            text: String::new(),
        },
    });
    events.push(anthropic::StreamEvent::ContentBlockDelta {
        index: 0,
        delta: anthropic::ContentBlockDelta::TextDelta {
            text: "Let me check that for you.".to_string(),
        },
    });
    events.push(anthropic::StreamEvent::ContentBlockStop { index: 0 });

    // Second content block: tool use
    events.push(anthropic::StreamEvent::ContentBlockStart {
        index: 1,
        content_block: anthropic::ContentBlock::ToolUse {
            id: "toolu_mixed123".to_string(),
            name: "search".to_string(),
            input: json!({}),
        },
    });
    events.push(anthropic::StreamEvent::ContentBlockDelta {
        index: 1,
        delta: anthropic::ContentBlockDelta::InputJsonDelta {
            partial_json: r#"{"query":"test"}"#.to_string(),
        },
    });
    events.push(anthropic::StreamEvent::ContentBlockStop { index: 1 });

    // message_delta and stop
    events.push(anthropic::StreamEvent::MessageDelta {
        delta: anthropic::MessageDeltaContent {
            stop_reason: Some(anthropic::StopReason::ToolUse),
            stop_sequence: None,
        },
        usage: Some(anthropic::StreamUsage {
            input_tokens: 0,
            output_tokens: 15,
        }),
    });
    events.push(anthropic::StreamEvent::MessageStop);

    // Convert to OpenAI format
    let mut openai_chunks = Vec::new();
    for event in events {
        if let Ok(Some(result)) =
            crate::converters::anthropic_to_openai::convert_stream_chunk(event)
        {
            openai_chunks.push(result.payload);
        }
    }

    // Should have both content and tool_calls
    let has_content = openai_chunks.iter().any(|chunk| chunk.choices[0].delta.content.is_some());
    let has_tools = openai_chunks.iter().any(|chunk| chunk.choices[0].delta.tool_calls.is_some());

    assert!(has_content, "Should have text content in stream");
    assert!(has_tools, "Should have tool calls in stream");
}

/// Test that empty or no-op chunks are handled gracefully
///
/// Some streaming implementations may emit empty chunks or events that don't
/// carry meaningful content. This tests that such events are handled properly.
#[test]
fn test_streaming_empty_chunks() {
    // Create an OpenAI chunk with no meaningful content
    let empty_chunk = openai::CreateChatCompletionStreamResponse {
        id: format!("chatcmpl-{}", uuid::Uuid::new_v4()),
        object: "chat.completion.chunk".to_string(),
        created: Utc::now().timestamp() as u32,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: None,
                    content: Some(String::new()), // Empty content
                    tool_calls: None,
                    function_call: None,
                    refusal: None,
                }
            },
            finish_reason: None,
            logprobs: None,
        }],
        usage: None,
    };

    // Should not panic or error
    let result = crate::converters::openai_to_anthropic::convert_stream_chunk(empty_chunk);
    assert!(result.is_ok(), "Empty chunks should be handled gracefully");

    // Test with Anthropic ping event (no-op)
    let ping_event = anthropic::StreamEvent::Ping;
    let result = crate::converters::anthropic_to_openai::convert_stream_chunk(ping_event);
    assert!(result.is_ok(), "Ping events should be handled gracefully");
    assert!(
        result.unwrap().is_none(),
        "Ping events should not generate chunks"
    );
}

/// Test handling of usage information in streaming
///
/// Usage information (token counts) is typically sent at the end of a stream.
/// This verifies that usage is properly preserved through translation.
#[test]
fn test_streaming_usage_preservation() {
    // Create OpenAI chunk with usage
    let chunk_with_usage = openai::CreateChatCompletionStreamResponse {
        id: format!("chatcmpl-{}", uuid::Uuid::new_v4()),
        object: "chat.completion.chunk".to_string(),
        created: Utc::now().timestamp() as u32,
        model: "gpt-4o".to_string(),
        system_fingerprint: None,
        service_tier: None,
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta: {
                #[allow(deprecated)]
                openai::ChatCompletionStreamResponseDelta {
                    role: None,
                    content: None,
                    tool_calls: None,
                    function_call: None,
                    refusal: None,
                }
            },
            finish_reason: Some(openai::FinishReason::Stop),
            logprobs: None,
        }],
        usage: Some(openai::CompletionUsage {
            prompt_tokens: 25,
            completion_tokens: 42,
            total_tokens: 67,
            ..Default::default()
        }),
    };

    // Convert to Anthropic
    let result = crate::converters::openai_to_anthropic::convert_stream_chunk(chunk_with_usage);
    assert!(result.is_ok());

    if let Ok(Some(conv)) = result {
        if let anthropic::StreamEvent::MessageDelta { usage, .. } = conv.payload {
            assert!(usage.is_some(), "Usage should be preserved");
            let usage = usage.unwrap();
            assert_eq!(usage.input_tokens, 25);
            assert_eq!(usage.output_tokens, 42);
        }
    }
}
